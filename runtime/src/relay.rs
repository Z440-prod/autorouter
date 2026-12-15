//! Route at App Server turn boundaries while keeping approvals and tool events on the native connection.
use crate::registry::{Catalog, Preferences, identifier};
use crate::routing::{self, Demand, Receipt};
use crate::rpc::{RELAY_FRAME, Result, Rpc};
use autorouter_core::State;
use futures_util::{SinkExt, StreamExt, stream::FuturesUnordered};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::net::{UnixListener, UnixStream};
use tokio::time::timeout;
use tokio_tungstenite::{
    accept_async_with_config,
    tungstenite::protocol::{Message, WebSocketConfig},
};

#[derive(Default)]
struct Thread {
    previous: Option<Receipt>,
    pending: Option<Pending>,
    switches: u64,
    announced: Option<(String, Option<String>)>,
    failures: u8,
    manual: bool,
    cwd: Option<std::path::PathBuf>,
    /// The project notes this conversation has been given.
    notes: Vec<Value>,
}

struct Pending {
    conn: u64,
    request: Value,
    turn_id: Option<String>,
    receipt: Receipt,
    started: Instant,
    objective: String,
    /// Failure counts by command. A later success of the same command clears it.
    progress: Progress,
    switch: Option<(String, Receipt)>,
}

impl Pending {
    fn failures(&self) -> u8 {
        self.progress
            .failing
            .values()
            .fold(0, |sum, check| sum.saturating_add(check.1))
    }
}

/// A terminal attached over `--remote` sends no working directory, so the server would use its
/// own, and it sends the generic workspace sandbox, which replaces the AutoRouter permission
/// profile. Fill in the first and drop the second, so the profile applies.
fn pin_workspace(message: &mut Value, cwd: &str) {
    let method = message["method"].as_str().unwrap_or_default();
    if !matches!(method, "thread/start" | "thread/fork" | "thread/resume") {
        return;
    }
    let starting = method == "thread/start";
    if let Some(params) = message["params"].as_object_mut() {
        if params
            .get("sandbox")
            .is_some_and(|s| s == "workspace-write")
        {
            params.insert("sandbox".into(), Value::Null);
        }
        // A resumed or forked session keeps the folder it was saved with.
        if starting && params.get("cwd").is_none_or(Value::is_null) {
            params.insert("cwd".into(), cwd.into());
        }
    }
}

struct Shared<'a> {
    cwd: String,
    threads: HashMap<String, Thread>,
    routes: Routing<'a>,
}

impl Shared<'_> {
    fn route(&mut self, message: &mut Value, conn: u64) -> Result<Option<Value>> {
        let notice = route_turn(message, &self.routes, &mut self.threads, conn)?;
        recall(message, &self.cwd, &mut self.threads);
        Ok(notice)
    }

    fn observe(&mut self, message: &Value, conn: u64) -> Outbound {
        // The folder of a new or resumed thread is in the server's answer.
        let started = &message["result"]["thread"];
        if let (Some(id), Some(cwd)) = (started["id"].as_str(), started["cwd"].as_str())
            && (self.threads.contains_key(id) || self.threads.len() < 128)
        {
            self.threads.entry(id.into()).or_default().cwd = Some(cwd.into());
        }
        observe(message, &mut self.threads, &mut self.routes, conn).unwrap_or_default()
    }
}

struct Routing<'a> {
    catalog: &'a Catalog,
    prefs: &'a Preferences,
    state: &'a State,
    allowance: Option<f64>,
    /// Turns are refused locally until a spent window resets, so nothing is retried against it.
    blocked_until: Option<u64>,
    code: bool,
    history: Vec<Receipt>,
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl Routing<'_> {
    fn record(&mut self, receipt: Receipt) {
        // History only tunes later choices; a failed write must not end the session.
        let _ = routing::record(self.state, receipt.clone());
        self.history.push(receipt);
        if self.history.len() > 128 {
            self.history.remove(0);
        }
    }
}

/// Messages the relay originates while watching a running turn.
#[derive(Default)]
struct Outbound {
    server: Option<Value>,
    client: Option<Value>,
    swallow: bool,
}

pub(crate) async fn launch(
    mut command: Command,
    state: &State,
    catalog: &Catalog,
    prefs: &Preferences,
    limits: &Value,
    socket: Option<&Path>,
    args: &[String],
) -> Result<()> {
    // Sandboxed tools are denied /tmp, so they cannot reach either socket.
    let dir = tempfile::Builder::new()
        .prefix("velocity-")
        .tempdir_in("/tmp")?;
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))?;
    let (upstream, mut engine) = match socket {
        Some(path) => (path.to_owned(), None),
        None => {
            let path = dir.path().join("engine.sock");
            let mut server = crate::engine_command()?;
            crate::controlled_config(&mut server, prefs, crate::has_code_host()?);
            server.args([
                "app-server",
                "--listen",
                &format!("unix://{}", path.display()),
            ]);
            let mut child = tokio::process::Command::from(server)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()?;
            timeout(Duration::from_secs(12), async {
                while !path.exists() {
                    if child.try_wait()?.is_some() {
                        return Err(std::io::Error::other(
                            "The App Server exited during startup",
                        ));
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Ok(())
            })
            .await??;
            (path, Some(child))
        }
    };
    let path = dir.path().join("app.sock");
    let listener = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    command
        .args(["--remote", &format!("unix://{}", path.display())])
        .args(args);
    let mut client = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()?;
    let shared = RefCell::new(Shared {
        cwd: std::env::current_dir()?
            .to_str()
            .ok_or("The working directory is not valid UTF-8")?
            .to_owned(),
        threads: HashMap::new(),
        routes: Routing {
            catalog,
            prefs,
            state,
            allowance: routing::remaining(limits),
            blocked_until: crate::registry::exhausted_for(limits).map(|wait| unix_now() + wait),
            code: prefs.code != Some(false),
            history: state.load(routing::HISTORY)?.unwrap_or_default(),
        },
    });
    // The terminal reconnects during startup and may hold several connections.
    let mut connections = FuturesUnordered::new();
    let mut opened = 0u64;
    let status = loop {
        tokio::select! {
            status = client.wait() => break status?,
            accepted = listener.accept() => {
                let stream = accepted?.0;
                if stream.peer_cred()?.uid() != rustix::process::geteuid().as_raw() {
                    continue;
                }
                if connections.len() < 16 {
                    opened += 1;
                    connections.push(serve(stream, &upstream, &shared, opened));
                }
            }
            Some(()) = connections.next() => (),
        }
    };
    drop(connections);
    if let Some(child) = &mut engine {
        if let Some(pid) = child
            .id()
            .and_then(|id| rustix::process::Pid::from_raw(id as i32))
        {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
        }
        let _ = timeout(Duration::from_secs(5), child.wait()).await;
    }
    client_result(status)
}

/// One terminal connection paired with its own App Server connection.
async fn serve(stream: UnixStream, upstream: &Path, shared: &RefCell<Shared<'_>>, conn: u64) {
    // A failed connection is closed. The terminal reports it and restores the screen itself.
    let _ = pipe(stream, upstream, shared, conn).await;
    for thread in shared.borrow_mut().threads.values_mut() {
        if thread.pending.as_ref().is_some_and(|p| p.conn == conn) {
            thread.pending = None;
        }
    }
}

async fn pipe(
    stream: UnixStream,
    upstream: &Path,
    shared: &RefCell<Shared<'_>>,
    conn: u64,
) -> Result<()> {
    let config = WebSocketConfig::default()
        .max_message_size(Some(RELAY_FRAME))
        .max_frame_size(Some(RELAY_FRAME));
    let mut downstream = timeout(
        Duration::from_secs(12),
        accept_async_with_config(stream, Some(config)),
    )
    .await??;
    let mut upstream = Rpc::connect_raw(upstream, RELAY_FRAME).await?;
    loop {
        tokio::select! {
            inbound = downstream.next() => {
                match inbound.transpose()? {
                    Some(Message::Text(text)) => {
                        let mut message: Value = serde_json::from_str(&text)?;
                        pin_workspace(&mut message, &shared.borrow().cwd);
                        let routed = shared.borrow_mut().route(&mut message, conn);
                        match routed {
                            Err(error) => downstream.send(Message::Text(json!({"id":message["id"],"error":{"code":-32602,"message":error.to_string()}}).to_string().into())).await?,
                            Ok(notice) => {
                                upstream.send(message).await?;
                                if let Some(notice) = notice {
                                    downstream.send(Message::Text(notice.to_string().into())).await?;
                                }
                            }
                        }
                    }
                    Some(Message::Ping(_)) => downstream.flush().await?,
                    Some(Message::Close(_)) | None => return Ok(()),
                    Some(Message::Pong(_)) => (),
                    _ => return Err("Unexpected terminal relay frame".into()),
                }
            }
            outgoing = upstream.receive() => {
                let message = outgoing?;
                let outbound = shared.borrow_mut().observe(&message, conn);
                if !outbound.swallow {
                    downstream.send(Message::Text(message.to_string().into())).await?;
                }
                if let Some(request) = outbound.server {
                    upstream.send(request).await?;
                }
                if let Some(notice) = outbound.client {
                    downstream.send(Message::Text(notice.to_string().into())).await?;
                }
            }
        }
    }
}

fn client_result(status: std::process::ExitStatus) -> Result<()> {
    if status.success() {
        Ok(())
    } else {
        Err(format!("Native terminal exited with {status}").into())
    }
}

/// Attaches the project notes to a user's turn as untrusted context under one key. The engine
/// records an entry again only when its text changes, so unchanged notes are not repeated.
fn recall(message: &mut Value, fallback: &str, threads: &mut HashMap<String, Thread>) {
    // Turns the terminal starts for itself, such as naming a session, ask for a fixed shape.
    if message["method"] != "turn/start" || !message["params"]["outputSchema"].is_null() {
        return;
    }
    let Some(thread) = message["params"]["threadId"]
        .as_str()
        .and_then(|id| threads.get_mut(id))
    else {
        return;
    };
    let prompt: Vec<&str> = message["params"]["input"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["text"].as_str())
        .collect();
    let cwd = message["params"]["cwd"]
        .as_str()
        .map(std::path::PathBuf::from)
        .or_else(|| thread.cwd.clone())
        .unwrap_or_else(|| fallback.into());
    let Some(text) =
        autorouter_runtime::recall::turn(&cwd, "openai", &prompt.join("\n"), &mut thread.notes)
    else {
        return;
    };
    if let Some(params) = message["params"].as_object_mut() {
        let context = params.entry("additionalContext").or_insert(Value::Null);
        if !context.is_object() {
            *context = json!({});
        }
        context["autorouter_memory"] = json!({"kind": "untrusted", "value": text});
    }
}

fn route_turn(
    message: &mut Value,
    routes: &Routing,
    threads: &mut HashMap<String, Thread>,
    conn: u64,
) -> Result<Option<Value>> {
    let method = message["method"].as_str().unwrap_or_default();
    if !matches!(method, "turn/start" | "thread/settings/update") {
        return Ok(None);
    }
    if method == "turn/start"
        && let Some(wait) = routes
            .blocked_until
            .and_then(|reset| reset.checked_sub(unix_now()))
            .filter(|wait| *wait > 0)
    {
        return Err(crate::exhausted_message(wait).into());
    }
    let Some(id) = message["params"]["threadId"]
        .as_str()
        .filter(|id| crate::session_id(id))
        .map(str::to_owned)
    else {
        return Ok(None);
    };
    if threads.len() >= 128 && !threads.contains_key(&id) {
        return Err("Too many routed threads in this terminal".into());
    }
    let thread = threads.entry(id.clone()).or_default();
    if method == "thread/settings/update" {
        if message["params"]["model"].is_string()
            || message["params"]["collaborationMode"]["settings"]["model"].is_string()
        {
            thread.manual = true;
        }
        return Ok(None);
    }
    if thread.manual || thread.pending.is_some() || !crate::auto(routes.prefs) {
        return Ok(None);
    }
    let params = &mut message["params"];
    let Some(input) = params["input"].as_array() else {
        return Ok(None);
    };
    let mut objective = String::new();
    for item in input {
        if item["type"] == "text"
            && let Some(text) = item["text"].as_str()
        {
            objective.push_str(text);
            objective.push('\n');
        }
    }
    let mut demand = Demand::assess(&objective, "", thread.failures);
    demand.image = input
        .iter()
        .any(|item| matches!(item["type"].as_str(), Some("image" | "localImage")));
    demand.follow_up(&objective, thread.previous.as_ref());
    let receipt = routing::select(
        routes.catalog,
        routes.prefs,
        &demand,
        routes.allowance,
        &routes.history,
        thread.previous.as_ref(),
    )?;
    params["model"] = json!(&receipt.model);
    params["effort"] = json!(&receipt.effort);
    if let Some(settings) = params
        .get_mut("collaborationMode")
        .and_then(|mode| mode.get_mut("settings"))
        .and_then(Value::as_object_mut)
    {
        settings.insert("model".into(), json!(&receipt.model));
        settings.insert("reasoning_effort".into(), json!(&receipt.effort));
    }
    let choice = (receipt.model.clone(), receipt.effort.clone());
    // The native status line cannot name the mode, so say it whenever the choice changes.
    let notice = (thread.announced.as_ref() != Some(&choice)).then(|| {
        json!({"method": "warning", "params": {"threadId": id, "message": format!(
            "AUTO · {} {} · Code Mode {} · {}", choice.0, choice.1.as_deref().unwrap_or(""),
            if routes.code { "on" } else { "off" }, receipt.reason)}})
    });
    thread.announced = Some(choice);
    thread.pending = Some(Pending {
        conn,
        request: message["id"].clone(),
        turn_id: None,
        receipt,
        started: Instant::now(),
        objective,
        progress: Progress::default(),
        switch: None,
    });
    Ok(notice)
}

fn observe(
    message: &Value,
    threads: &mut HashMap<String, Thread>,
    routes: &mut Routing,
    conn: u64,
) -> Result<Outbound> {
    let mut outbound = Outbound::default();
    let params = &message["params"];
    if message["method"] == "account/rateLimits/updated" {
        if let Some(limit) = routing::remaining(params) {
            routes.allowance = Some(limit);
            routes.blocked_until =
                crate::registry::exhausted_for(params).map(|wait| unix_now() + wait);
        }
        return Ok(outbound);
    }
    if message["method"].is_null() {
        for (id, thread) in threads.iter_mut() {
            let Some(pending) = thread.pending.as_mut().filter(|p| p.conn == conn) else {
                continue;
            };
            if pending
                .switch
                .as_ref()
                .is_some_and(|(sent, _)| message["id"] == sent.as_str())
            {
                outbound.swallow = true;
                let (_, next) = pending.switch.take().ok_or("Missing model switch")?;
                // Only an acknowledged update is recorded or announced as a switch.
                if message["result"]["status"] == "applied" {
                    let mut missed = pending.receipt.clone();
                    missed.completed = Some(false);
                    routes.record(missed);
                    outbound.client = Some(json!({"method": "warning", "params": {
                        "threadId": id,
                        "message": format!("AUTO switched to {} {} for the next step: {}",
                            next.model, next.effort.as_deref().unwrap_or(""), next.reason)}}));
                    thread.announced = Some((next.model.clone(), next.effort.clone()));
                    pending.receipt = next;
                }
                break;
            }
            if pending.request == message["id"] {
                if message["error"].is_object() {
                    thread.pending = None;
                } else {
                    pending.turn_id = message["result"]["turn"]["id"].as_str().map(str::to_owned);
                }
                break;
            }
        }
        return Ok(outbound);
    }
    let Some(id) = params["threadId"].as_str() else {
        return Ok(outbound);
    };
    let Some(thread) = threads.get_mut(id) else {
        return Ok(outbound);
    };
    let Some(pending) = thread.pending.as_mut().filter(|p| p.conn == conn) else {
        return Ok(outbound);
    };
    let current_turn = pending.turn_id.as_deref() == params["turnId"].as_str();
    match message["method"].as_str() {
        Some("turn/started") => pending.turn_id = params["turn"]["id"].as_str().map(str::to_owned),
        Some("item/completed") if current_turn => {
            if !pending.progress.note(&params["item"])
                || pending.failures() < 2
                || pending.switch.is_some()
                || thread.manual
            {
                return Ok(outbound);
            }
            let demand = Demand::assess(&pending.objective, "repair", pending.failures());
            if demand.level <= pending.receipt.level {
                return Ok(outbound);
            }
            let next = routing::select(
                routes.catalog,
                routes.prefs,
                &demand,
                routes.allowance,
                &routes.history,
                None,
            )?;
            if next.model == pending.receipt.model && next.effort == pending.receipt.effort {
                return Ok(outbound);
            }
            thread.switches += 1;
            let request = format!("autorouter-switch-{}", thread.switches);
            outbound.server = Some(json!({"id": request, "method": "turn/settings/update",
                "params": {"threadId": id, "turnId": pending.turn_id,
                           "model": next.model, "effort": next.effort}}));
            pending.switch = Some((request, next));
        }
        Some("model/rerouted") if current_turn => {
            if let Some(model) = params["toModel"].as_str().filter(|model| identifier(model)) {
                pending.receipt.model = model.to_owned();
            }
        }
        Some("turn/completed") if pending.turn_id.as_deref() == params["turn"]["id"].as_str() => {
            let status = &params["turn"]["status"];
            let mut receipt = pending.receipt.clone();
            let failures = pending.failures();
            thread.failures = match status.as_str() {
                Some("completed") => failures,
                Some("failed") => thread.failures.saturating_add(1).max(failures),
                _ => thread.failures,
            };
            receipt.completed = match status.as_str() {
                Some("completed") => Some(pending.progress.failing.is_empty()),
                Some("failed") => Some(false),
                _ => None,
            };
            receipt.elapsed_ms = Some(pending.started.elapsed().as_millis() as u64);
            routes.record(receipt.clone());
            thread.previous = Some(receipt);
            thread.pending = None;
        }
        _ => (),
    }
    Ok(outbound)
}

/// True when some step of a shell command runs tests, a build or a linter. Only those say the
/// work is wrong: probes for files, history or tools exit non-zero while the model is just looking.
fn verifies(command: &str) -> bool {
    let script = command.split_once(" -lc ").map_or(command, |(_, script)| {
        let script = script.trim();
        ['\'', '"']
            .iter()
            .find_map(|&q| script.strip_prefix(q)?.strip_suffix(q))
            .unwrap_or(script)
    });
    let mut quote = None;
    let mut steps = script.split(move |c: char| match quote {
        Some(open) => {
            if c == open {
                quote = None;
            }
            false
        }
        None if c == '\'' || c == '"' => {
            quote = Some(c);
            false
        }
        None => matches!(c, ';' | '|' | '&' | '\n'),
    });
    steps.any(|step| {
        let mut words = step
            .split_whitespace()
            .map(|word| word.trim_matches(['\'', '"', '(', ')']))
            .skip_while(|word| word.is_empty() || word.contains('='));
        let Some(program) = words.next().and_then(|word| word.rsplit('/').next()) else {
            return false;
        };
        let args: Vec<&str> = words.collect();
        match program {
            "pytest" | "tox" | "nox" | "make" | "ctest" | "mvn" | "gradle" | "gradlew" | "tsc"
            | "mypy" | "ruff" | "eslint" | "jest" | "vitest" => true,
            "cargo" | "go" | "npm" | "pnpm" | "yarn" => args
                .iter()
                .any(|arg| matches!(*arg, "test" | "build" | "check" | "clippy" | "vet" | "run")),
            _ if program.starts_with("python") => args.iter().any(|arg| {
                let name = arg.rsplit('/').next().unwrap_or(arg);
                matches!(*arg, "unittest" | "pytest")
                    || (name.starts_with("test") && name.ends_with(".py"))
            }),
            _ => false,
        }
    })
}

/// What a turn has tried. A failing test is ordinary development; a check that still fails after
/// the files were changed again is a repair that did not work.
#[derive(Default)]
struct Progress {
    edits: u32,
    /// Per failing check: the edit count when it last failed, and its unsuccessful repairs.
    failing: HashMap<String, (u32, u8)>,
}

impl Progress {
    /// Returns true when this item shows another repair that did not work.
    fn note(&mut self, item: &Value) -> bool {
        if item["type"] == "fileChange" {
            self.edits += u32::from(item["status"] == "completed");
            return false;
        }
        let (Some(command), Some(code)) = (item["command"].as_str(), item["exitCode"].as_i64())
        else {
            return false;
        };
        if code == 0 {
            self.failing.remove(command);
            return false;
        }
        let inspection = item["commandActions"].as_array().is_some_and(|actions| {
            !actions.is_empty()
                && actions.iter().all(|action| {
                    matches!(
                        action["type"].as_str(),
                        Some("read" | "listFiles" | "search")
                    )
                })
        });
        if inspection
            || !verifies(command)
            || (self.failing.len() >= 64 && !self.failing.contains_key(command))
        {
            return false;
        }
        let edits = self.edits;
        let check = self.failing.entry(command.to_owned()).or_insert((edits, 0));
        if check.0 == edits {
            return false;
        }
        *check = (edits, check.1.saturating_add(1));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    include!("catalog_fixture.rs");

    fn command(code: i64, kind: &str) -> Value {
        json!({"method": "item/completed", "params": {"threadId": "t", "turnId": "u", "item": {
            "type": "commandExecution", "command": "cargo test", "exitCode": code,
            "commandActions": [{"type": kind}]}}})
    }

    #[test]
    fn a_new_remote_session_gets_this_folder_and_the_profile() {
        let mut start = serde_json::json!({"method": "thread/start",
            "params": {"cwd": null, "sandbox": "workspace-write"}});
        pin_workspace(&mut start, "/work");
        assert_eq!(
            start["params"],
            serde_json::json!({"cwd": "/work", "sandbox": null})
        );
        let mut resume = serde_json::json!({"method": "thread/resume",
            "params": {"sandbox": "workspace-write", "cwd": null}});
        pin_workspace(&mut resume, "/work");
        assert_eq!(
            resume["params"],
            serde_json::json!({"cwd": null, "sandbox": null})
        );
    }

    #[test]
    fn only_checks_of_the_work_count_as_failures() {
        // Each of these exited non-zero in a live run and escalated a task that needed no help.
        for probe in [
            "for path in AGENTS.md ../AGENTS.md; do if test -f \"$path\"; then cat \"$path\"; fi; done",
            "/bin/bash -lc 'git log -5 --oneline'",
            "cat /home/u/skills/ponytail/SKILL.md; rg --files -g AGENTS.md",
            "rg -n 'unittest|pytest' .",
            "cat median.py test_median.py",
            "/bin/bash -lc false",
            "test -f does-not-exist",
        ] {
            assert!(!verifies(probe), "{probe}");
        }
        for check in [
            "/bin/bash -lc 'python3 -m unittest'",
            "cd app && PYTHONPATH=. pytest -q",
            "python3 -B tests/test_pager.py",
            "cargo test --workspace",
            "npm run lint",
            "make check",
        ] {
            assert!(verifies(check), "{check}");
        }
    }

    #[test]
    fn repairs_that_fail_switch_within_the_turn_and_only_once_applied() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let state = State::open(dir.path().into()).unwrap();
        let (catalog, prefs) = (catalog(), Preferences::default());
        let mut routes = Routing {
            catalog: &catalog,
            prefs: &prefs,
            state: &state,
            allowance: None,
            blocked_until: None,
            code: true,
            history: Vec::new(),
        };
        let mut threads = HashMap::new();
        let mut start = json!({"id": 7, "method": "turn/start", "params": {"threadId": "t",
            "input": [{"type": "text", "text": "Add a flag to the parser"}]}});
        route_turn(&mut start, &routes, &mut threads, 1).unwrap();
        assert_eq!(start["params"]["model"], "gpt-6.2-sol");
        let see =
            |m: Value, threads: &mut _, routes: &mut _| observe(&m, threads, routes, 1).unwrap();
        see(
            json!({"id": 7, "result": {"turn": {"id": "u"}}}),
            &mut threads,
            &mut routes,
        );
        let patch = || {
            json!({"method": "item/completed", "params": {"threadId": "t", "turnId": "u",
                "item": {"type": "fileChange", "status": "completed"}}})
        };
        // Reproducing, re-running and one failed repair are ordinary development.
        for quiet in [
            command(1, "search"),
            command(1, "unknown"),
            command(1, "unknown"),
            patch(),
            command(1, "unknown"),
            patch(),
        ] {
            assert!(see(quiet, &mut threads, &mut routes).server.is_none());
        }
        let other = observe(&command(1, "unknown"), &mut threads, &mut routes, 2).unwrap();
        assert!(
            other.server.is_none(),
            "another connection's copy is ignored"
        );
        let switch = see(command(1, "unknown"), &mut threads, &mut routes);
        let request = switch.server.unwrap();
        assert_eq!(request["method"], "turn/settings/update");
        assert_eq!(request["params"]["model"], "gpt-6.3-astra");
        assert!(
            switch.client.is_none(),
            "not announced before the engine applies it"
        );
        let applied = see(
            json!({"id": request["id"], "result": {"status": "applied"}}),
            &mut threads,
            &mut routes,
        );
        assert!(applied.swallow && applied.client.is_some());
        see(command(0, "unknown"), &mut threads, &mut routes);
        see(
            json!({"method": "turn/completed", "params": {"threadId": "t",
                "turn": {"id": "u", "status": "completed"}}}),
            &mut threads,
            &mut routes,
        );
        let last = routes.history.last().unwrap();
        assert_eq!(
            (last.model.as_str(), last.completed),
            ("gpt-6.3-astra", Some(true))
        );
        assert_eq!(routes.history[0].completed, Some(false));
    }
}
