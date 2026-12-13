//! The JSON-lines protocol between an orchestrator and one adapter. One request per line; while it
//! runs, events and tool calls go out and steering or cancellation come in.
use crate::{Anthropic, Cancelled, Host, Local, OpenAi, Provider, ProviderError, Turn};
use serde_json::{Map, Value, json};
use std::io::{BufRead, Write};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

struct Pipe {
    input: Receiver<Value>,
}

fn emit(value: Value) {
    let mut out = std::io::stdout().lock();
    // A closed pipe means the orchestrator has gone; the adapter's own deadline still applies.
    let _ = writeln!(out, "{value}").and_then(|()| out.flush());
}

impl Host for Pipe {
    fn event(&mut self, event: Value) {
        emit(json!({"event": event}));
    }

    fn usage(&mut self, usage: &Map<String, Value>) {
        emit(json!({"usage": usage}));
    }

    fn tool(&mut self, params: &Value) -> (bool, String) {
        emit(json!({"tool": params}));
        loop {
            match self.input.recv() {
                Ok(answer) if answer["tool"].is_array() => {
                    return (
                        answer["tool"][0] == true,
                        answer["tool"][1].as_str().unwrap_or_default().to_owned(),
                    );
                }
                Ok(answer) if answer["cancel"] != true => (),
                _ => return (false, "Cancelled by operator".into()),
            }
        }
    }

    fn poll(&mut self) -> Result<Option<String>, Cancelled> {
        match self.input.try_recv() {
            Ok(message) if message["cancel"] == true => Err(Cancelled),
            Ok(message) => Ok(message["steer"].as_str().map(str::to_owned)),
            Err(std::sync::mpsc::TryRecvError::Empty) => Ok(None),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Err(Cancelled),
        }
    }
}

enum Adapter {
    OpenAi(Box<OpenAi>),
    Anthropic(Anthropic),
    Local(Local),
}

fn adapter(request: &Value) -> Result<Adapter, ProviderError> {
    let seconds = |key: &str, default: f64| {
        Duration::from_secs_f64(
            request[key]
                .as_f64()
                .unwrap_or(default)
                .clamp(0.01, 86_400.0),
        )
    };
    Ok(match request["provider"].as_str() {
        Some("openai") => Adapter::OpenAi(Box::new(OpenAi::new(
            request["binary"].as_str().map(str::to_owned),
            request["transport"].as_str().unwrap_or("app-server"),
            seconds("adapterTimeout", 180.0),
        ))),
        Some("anthropic") => Adapter::Anthropic(Anthropic::from_env()),
        Some("local") => Adapter::Local(Local::new(request["url"].as_str().unwrap_or_default())?),
        _ => return Err(ProviderError::new("Unknown provider", None)),
    })
}

fn handle(adapter: &mut Adapter, request: &Value, host: &mut Pipe) -> Result<Value, ProviderError> {
    let provider: &mut dyn Provider = match adapter {
        Adapter::OpenAi(openai) => {
            openai.tools = request["tools"].clone();
            openai.as_mut()
        }
        Adapter::Anthropic(anthropic) => anthropic,
        Adapter::Local(local) => local,
    };
    match request["op"].as_str() {
        Some("status") => provider.status(request["models"] != false, host),
        Some("models") => provider.models(host),
        Some("run") => {
            let reply = provider.run(
                &Turn {
                    prompt: request["prompt"].as_str().unwrap_or_default(),
                    schema: &request["schema"],
                    model: request["model"].as_str().unwrap_or_default(),
                    effort: request["effort"].as_str(),
                    max_output: request["maxOutput"].as_u64().unwrap_or(4096),
                    thread: request["thread"].as_str().filter(|t| !t.is_empty()),
                    timeout: Duration::from_secs_f64(
                        request["timeout"]
                            .as_f64()
                            .unwrap_or(180.0)
                            .clamp(0.01, 86_400.0),
                    ),
                },
                host,
            )?;
            Ok(json!({"text": reply.text, "usage": reply.usage, "thread": reply.thread}))
        }
        _ => Err(ProviderError::new("Unknown operation", None)),
    }
}

/// Serves requests from standard input until it closes. The adapter, and with it the official
/// client process and its loaded threads, lives as long as this loop.
pub fn serve() {
    let (send, input) = channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if let Ok(value) = serde_json::from_str::<Value>(&line)
                && send.send(value).is_err()
            {
                break;
            }
        }
    });
    let mut host = Pipe { input };
    let mut current: Option<Adapter> = None;
    while let Ok(request) = host.input.recv() {
        // A late cancel or tool answer from the previous request is not a new request.
        if request["op"].is_null() {
            continue;
        }
        let result = match current.take().map_or_else(|| adapter(&request), Ok) {
            Ok(mut active) => {
                let result = handle(&mut active, &request, &mut host);
                current = Some(active);
                result
            }
            Err(error) => Err(error),
        };
        emit(match result {
            Ok(value) => json!({"ok": value}),
            Err(error) => json!({"error": error.to_json()}),
        });
    }
}
