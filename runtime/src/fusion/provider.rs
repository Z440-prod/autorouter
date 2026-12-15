//! One thread per provider. It owns the adapter, so the official client and its threads persist
//! across calls, and applies the cross-process lock and circuit breaker around each call.

// Matches the provider crate: an error carries its usage and is built once per failed call.
#![allow(clippy::result_large_err)]

use super::{Fail, atomic, interrupted, milliseconds, protocol::encode, run::now};
use autorouter_providers::{
    Anthropic, Cancelled, Host, Local, OpenAi, Provider, ProviderError, Reply, Turn,
};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{RecvTimeoutError, Sender, channel},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

pub struct Call {
    pub node: String,
    pub generation: u64,
    pub prompt: String,
    pub schema: Value,
    pub model: String,
    pub effort: Option<String>,
    pub max_output: u64,
    pub thread: Option<String>,
    pub timeout: Duration,
    pub context_bytes: usize,
    /// Mediated tools offered to this turn, or null.
    pub tools: Value,
}

pub struct Done {
    pub node: String,
    pub seconds: f64,
    pub result: Result<Reply, ProviderError>,
}

pub enum Message {
    Event(String, Value),
    Done(Box<Done>),
    /// A tool request from a running turn, answered by the thread that owns the workbench.
    Tool(Value, Sender<(bool, String)>),
    /// The running turn's own usage report.
    Usage(Map<String, Value>),
}

/// What the run tells its provider threads while a turn is in progress.
#[derive(Default)]
pub struct Signals {
    /// The task token budget is exceeded; cancel the turn.
    pub over_budget: AtomicBool,
    /// The run is ending; no further tool request will be answered.
    pub closing: AtomicBool,
}

/// The offline fixture provider used by tests and demonstrations.
struct Mock {
    responses: Map<String, Value>,
    tools: Value,
    /// Turns already served per node, for fixtures that answer successive turns differently.
    turns: BTreeMap<String, usize>,
}

impl Provider for Mock {
    fn tools(&mut self, tools: Value) {
        self.tools = tools;
    }
    fn status(&mut self, _: bool, _: &mut dyn Host) -> Result<Value, ProviderError> {
        Ok(Value::Null)
    }
    fn models(&mut self, _: &mut dyn Host) -> Result<Value, ProviderError> {
        Ok(json!([{"model": "fixture"}]))
    }
    fn run(&mut self, turn: &Turn, host: &mut dyn Host) -> Result<Reply, ProviderError> {
        let prompt: Value = serde_json::from_str(turn.prompt).unwrap_or_default();
        let tag = prompt["task"].as_str().unwrap_or("").to_owned();
        if let Some(pause) = std::env::var("AUTOROUTER_MOCK_DELAY")
            .ok()
            .and_then(|v| v.parse::<f64>().ok())
        {
            let deadline = Instant::now() + Duration::from_secs_f64(pause.clamp(0.0, 30.0));
            while Instant::now() < deadline {
                host.poll()
                    .map_err(|_| ProviderError::new("Cancelled by operator", Some("cancelled")))?;
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        let mut response = self.responses.get(&tag).ok_or_else(|| {
            ProviderError::new(format!("Mock fixture has no response for {tag}"), None)
        })?;
        if let Some(turns) = response.as_array() {
            let turn = self.turns.entry(tag).or_default();
            response = turns
                .get((*turn).min(turns.len().saturating_sub(1)))
                .unwrap_or(&Value::Null);
            *turn += 1;
        }
        // Agentic fixtures script tool calls before their reply.
        let response = match response.get("reply").filter(|_| !self.tools.is_null()) {
            Some(reply) => {
                for call in response["calls"].as_array().into_iter().flatten() {
                    let arguments = call.get("args").cloned().unwrap_or_else(|| json!({}));
                    host.tool(&json!({"tool": call["tool"], "arguments": arguments}));
                }
                reply
            }
            None => response,
        };
        Ok(Reply {
            text: encode(response),
            ..Reply::default()
        })
    }
}

/// What a running turn observes: the operator's control file and the interrupt signal.
struct Control {
    node: String,
    generation: u64,
    directory: PathBuf,
    events: Sender<Message>,
    cancelled: Option<String>,
    signals: Arc<Signals>,
}

impl Control {
    fn check(&mut self) -> Result<Option<String>, Cancelled> {
        if interrupted() {
            self.cancelled = Some("Cancelled by operator".into());
            return Err(Cancelled);
        }
        if self.signals.over_budget.load(Ordering::Relaxed) {
            self.cancelled =
                Some("Task token budget exceeded; the candidate is checkpointed".into());
            return Err(Cancelled);
        }
        let request = self.directory.join(format!("control-{}.json", self.node));
        let reading = request.with_extension("processing");
        if fs::rename(&request, &reading).is_err() {
            return Ok(None);
        }
        let data = fs::read(&reading)
            .ok()
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok());
        let _ = fs::remove_file(&reading);
        let Some(data) = data.filter(|d| d["generation"] == self.generation) else {
            return Ok(None);
        };
        let action = data["action"].as_str().unwrap_or("cancel");
        if action != "redirect" {
            self.cancelled = Some(format!("{action} requested by operator"));
            return Err(Cancelled);
        }
        Ok(data["text"].as_str().map(str::to_owned))
    }
}

impl Host for Control {
    fn event(&mut self, event: Value) {
        let _ = self.events.send(Message::Event(self.node.clone(), event));
    }
    fn usage(&mut self, usage: &Map<String, Value>) {
        let _ = self.events.send(Message::Usage(usage.clone()));
    }
    fn tool(&mut self, params: &Value) -> (bool, String) {
        let (reply, answer) = channel();
        let cancelled = || (false, "Cancelled by operator".to_owned());
        if self
            .events
            .send(Message::Tool(params.clone(), reply))
            .is_err()
        {
            return cancelled();
        }
        loop {
            match answer.recv_timeout(Duration::from_millis(100)) {
                Ok(result) => return result,
                Err(RecvTimeoutError::Disconnected) => return cancelled(),
                Err(RecvTimeoutError::Timeout) => {
                    if interrupted() || self.signals.closing.load(Ordering::Relaxed) {
                        return cancelled();
                    }
                }
            }
        }
    }
    fn poll(&mut self) -> Result<Option<String>, Cancelled> {
        self.check()
    }
}

struct Breaker {
    until: f64,
    kind: String,
    failures: u64,
}

fn read_breaker(path: &PathBuf) -> Breaker {
    let data: Value = fs::read(path)
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default();
    match (data.as_f64(), data["until"].as_f64()) {
        (Some(until), _) => Breaker {
            until,
            kind: "rate_limit".into(),
            failures: 0,
        },
        (None, Some(until)) => Breaker {
            until,
            kind: data["kind"].as_str().unwrap_or("rate_limit").into(),
            failures: data["failures"].as_u64().unwrap_or(0),
        },
        _ => Breaker {
            until: 0.0,
            kind: "rate_limit".into(),
            failures: 0,
        },
    }
}

fn local_time(seconds: f64) -> String {
    std::process::Command::new("date")
        .args([
            "-d",
            &format!("@{}", seconds as u64),
            "+%Y-%m-%d %H:%M:%S %Z",
        ])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default()
}

fn guarded(
    name: &str,
    adapter: &mut dyn Provider,
    call: &Call,
    circuit: &PathBuf,
    control: &mut Control,
) -> Result<Reply, ProviderError> {
    let plain = |e: std::io::Error| {
        let _ = e;
        ProviderError::new(
            "Invalid or unavailable provider response",
            Some("invalid_output"),
        )
    };
    fs::create_dir_all(circuit).map_err(plain)?;
    let lock = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(circuit.join(format!("{name}.lock")))
        .map_err(plain)?;
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive)
        .map_err(|_| ProviderError::new(format!("{name} is busy"), None))?;
    let cutoff = circuit.join(format!("{name}.until"));
    let breaker = read_breaker(&cutoff);
    let limited = |kind: &str| ["subscription_exhausted", "rate_limit"].contains(&kind);
    if breaker.until > now() {
        return Err(ProviderError {
            limited: limited(&breaker.kind),
            reset: Some(breaker.until),
            ..ProviderError::new(
                format!(
                    "{name} is cooling down ({}) until {}",
                    breaker.kind,
                    local_time(breaker.until)
                ),
                Some(&breaker.kind),
            )
        });
    }
    let cancelled = |control: &Control| {
        ProviderError::new(
            control
                .cancelled
                .as_deref()
                .unwrap_or("Cancelled by operator"),
            Some("cancelled"),
        )
    };
    let outcome = (|| {
        let mut prompt = call.prompt.clone();
        if let Some(instruction) = control.check().map_err(|_| cancelled(control))? {
            let mut data: Value = serde_json::from_str(&prompt).unwrap_or_default();
            data["operator_redirect"] = instruction.into();
            prompt = encode(&data);
            if prompt.len() > call.context_bytes {
                return Err(ProviderError::new(
                    "Operator redirect exceeds the context budget",
                    None,
                ));
            }
        }
        control.event(json!({"kind": "dispatch", "generation": call.generation}));
        let reply = adapter.run(
            &Turn {
                prompt: &prompt,
                schema: &call.schema,
                model: &call.model,
                effort: call.effort.as_deref(),
                max_output: call.max_output,
                thread: call.thread.as_deref(),
                timeout: call.timeout,
            },
            control,
        );
        let reply = match reply {
            Err(mut error) if error.kind == "cancelled" && control.cancelled.is_some() => {
                error.message = cancelled(control).message;
                return Err(error);
            }
            other => other?,
        };
        let late = match control.check() {
            Ok(None) => return Ok(reply),
            Ok(Some(_)) => "Redirect arrived after the provider finished".to_owned(),
            Err(_) => cancelled(control).message,
        };
        Err(ProviderError {
            thread: reply.thread,
            usage: reply.usage,
            ..ProviderError::new(late, Some("cancelled"))
        })
    })();
    match &outcome {
        Err(error) if error.limited || error.kind == "overloaded" => {
            let failures = breaker.failures + 1;
            let wait = if error.limited {
                300.0
            } else {
                f64::min(900.0, 15.0 * 2f64.powi(failures.min(16) as i32))
            };
            let until = error.reset.unwrap_or_else(|| now() + wait);
            let state = json!({"until": until, "kind": error.kind, "failures": failures});
            let _ = atomic(&cutoff, state.to_string().as_bytes());
        }
        Ok(_) => {
            let _ = fs::remove_file(&cutoff); // a success closes the breaker
        }
        _ => {}
    }
    outcome
}

/// Builds the adapter named by an admission spec, on the thread that will own it.
fn adapter(spec: &Value) -> Result<Box<dyn Provider>, ProviderError> {
    let text = |key: &str| spec[key].as_str().unwrap_or_default();
    Ok(match text("provider") {
        "openai" => Box::new(OpenAi::new(
            spec["binary"].as_str().map(str::to_owned),
            spec["transport"].as_str().unwrap_or("app-server"),
            Duration::from_secs_f64(
                spec["timeout"]
                    .as_f64()
                    .unwrap_or(180.0)
                    .clamp(0.01, 86_400.0),
            ),
        )),
        "anthropic" => Box::new(Anthropic::from_env()),
        "local" => Box::new(Local::new(text("url"))?),
        "mock" => {
            let raw = fs::read(text("fixture"))
                .ok()
                .filter(|raw| raw.len() <= 1_000_000);
            match raw.and_then(|raw| serde_json::from_slice(&raw).ok()) {
                Some(Value::Object(responses)) => Box::new(Mock {
                    responses,
                    tools: Value::Null,
                    turns: BTreeMap::new(),
                }),
                _ => return Err(ProviderError::new("Invalid offline provider fixture", None)),
            }
        }
        _ => return Err(ProviderError::new("Unknown provider", None)),
    })
}

/// Dropping the worker closes its channel; the thread then ends and closes the adapter.
pub struct Worker {
    calls: Option<Sender<Call>>,
    thread: Option<JoinHandle<()>>,
    pub agentic: bool,
}

impl Worker {
    pub fn start(
        name: String,
        spec: Value,
        directory: PathBuf,
        circuit: PathBuf,
        events: Sender<Message>,
        signals: Arc<Signals>,
    ) -> Self {
        let agentic = spec["agentic"] == true;
        let (calls, incoming) = channel::<Call>();
        let thread = std::thread::spawn(move || {
            let mut current = None;
            for call in incoming {
                let started = Instant::now();
                let mut control = Control {
                    node: call.node.clone(),
                    generation: call.generation,
                    directory: directory.clone(),
                    events: events.clone(),
                    cancelled: None,
                    signals: signals.clone(),
                };
                if current.is_none() {
                    current = Some(adapter(&spec));
                }
                let result = match current.as_mut() {
                    Some(Ok(adapter)) => {
                        adapter.tools(call.tools.clone());
                        guarded(&name, adapter.as_mut(), &call, &circuit, &mut control)
                    }
                    Some(Err(error)) => {
                        Err(ProviderError::new(error.message.clone(), Some(&error.kind)))
                    }
                    None => Err(ProviderError::new("Unknown provider", None)),
                };
                let done = Done {
                    node: call.node,
                    seconds: milliseconds(started.elapsed()),
                    result,
                };
                if events.send(Message::Done(Box::new(done))).is_err() {
                    break;
                }
            }
        });
        Self {
            calls: Some(calls),
            thread: Some(thread),
            agentic,
        }
    }

    pub fn send(&self, call: Call) -> Result<(), Fail> {
        self.calls
            .as_ref()
            .and_then(|calls| calls.send(call).ok())
            .ok_or_else(|| Fail::Runtime("A provider thread stopped".into()))
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.calls.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
