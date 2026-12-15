//! The structured backend of the Fusion terminal frontend: newline-delimited JSON on standard input
//! and output, with no socket. Every task runs in a child `run` process of this executable, which
//! reports checkpoints as framed lines on its standard error. A failing task cannot take the
//! interface down, and the terminal runs exactly the path the command line runs.
//!
//! Request `{"id": N, "op": NAME, ...}`; reply `{"id": N, "ok": true, "data": ...}` or
//! `{"id": N, "ok": false, "error": "..."}`; events `{"event": NAME, ...}` at any time.

use super::{Fail, admit, atomic, git, local, protocol, task_id, workspace, workspace_dir};
use autorouter_core::task::Task;
use serde_json::{Map, Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    thread,
    time::Instant,
};

/// Marks an event frame on a child's standard error.
pub(crate) const FRAME: char = '\u{1e}';
/// Set on a child whose checkpoints should be reported as frames.
pub(crate) const EVENTS: &str = "AUTOROUTER_EVENTS";

const PROVIDERS: [&str; 4] = ["openai", "anthropic", "local", "mock"];
const EFFORTS: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

fn invalid(message: impl Into<String>) -> Fail {
    Fail::Invalid(message.into())
}

fn runtime(error: impl std::fmt::Display) -> Fail {
    Fail::Runtime(error.to_string())
}

fn integration(name: &str) -> &'static str {
    match name {
        "openai" => "Codex App Server (official client, ChatGPT login)",
        "anthropic" => {
            "Native Claude Code session via MCP + skills; API only with explicit paid opt-in"
        }
        "local" => "llama.cpp loopback /v1 (managed optional worker)",
        _ => "Offline fixtures (no inference)",
    }
}

fn repository() -> Result<PathBuf, Fail> {
    super::repository().map_err(runtime)
}

fn state_root(root: &Path) -> Result<PathBuf, Fail> {
    let workspace = workspace_dir(root).map_err(runtime)?;
    workspace
        .ancestors()
        .nth(2)
        .map(Path::to_path_buf)
        .ok_or_else(|| runtime("Invalid state directory"))
}

fn task_directory(root: &Path, task: &str) -> Result<PathBuf, Fail> {
    if !task_id(task) {
        return Err(invalid("Invalid Fusion task ID"));
    }
    Ok(workspace_dir(root)
        .map_err(runtime)?
        .join("fusion")
        .join(task))
}

fn load(root: &Path, task: &str) -> Result<Task, Fail> {
    super::open_store(root)
        .map_err(runtime)?
        .get(task)
        .map_err(|e| invalid(e.to_string()))
}

fn recent(root: &Path, limit: u32) -> Result<Vec<Task>, Fail> {
    super::open_store(root)
        .map_err(runtime)?
        .recent(limit)
        .map_err(runtime)
}

fn head(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

fn pick(value: &Value, keys: &[&str]) -> Value {
    Value::Object(
        keys.iter()
            .map(|k| ((*k).to_owned(), value[*k].clone()))
            .collect(),
    )
}

/// What the frontend shows of a task.
pub(crate) fn snapshot(task: &Task, root: &Path) -> Result<Value, Fail> {
    let mut state = task.report(super::claude_installed()).map_err(runtime)?;
    let attempts: Vec<Value> = state["attempts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| {
            pick(
                a,
                &[
                    "node",
                    "role",
                    "provider",
                    "model",
                    "effort",
                    "status",
                    "usage",
                    "seconds",
                    "transport",
                    "model_reason",
                    "error",
                    "limited",
                    "reset",
                ],
            )
        })
        .collect();
    let nodes: Map<String, Value> = state["nodes"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, n)| {
            let objective = head(n["objective"].as_str().unwrap_or_default(), 300);
            let shown = json!({"status": n["status"], "provider": n["provider"],
                "depends_on": n["depends_on"], "files": n["files"], "objective": objective,
                "summary": n["handoff"]["summary"], "error": n["error"]});
            (name.clone(), shown)
        })
        .collect();
    if let Some(route) = state["route"].as_object_mut() {
        route.shift_remove("writer_scores");
    }
    let verification: Vec<Value> = state["verification"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            json!({"argv": r["argv"], "passed": r["passed"], "exit_code": r["exit_code"],
                   "repository": r.get("repository").cloned().unwrap_or("main".into())})
        })
        .collect();
    let mut uncommitted = Map::from_iter([("main".to_owned(), state["uncommitted"].clone())]);
    for (name, item) in state["repos"].as_object().into_iter().flatten() {
        uncommitted.insert(name.clone(), item["uncommitted"].clone());
    }
    let mut out = pick(
        &state,
        &[
            "id",
            "status",
            "mode",
            "strategy",
            "lead",
            "route",
            "created",
            "updated",
            "wall_seconds",
            "limits",
            "verify",
            "branch",
            "error",
            "allowances",
            "tools",
            "branches",
            "unpublished",
            "dirty_mode",
            "budget",
            "claude",
            "recovery",
            "contributions",
            "read_only",
            "usage",
            "usage_total",
        ],
    );
    out["objective"] = head(state["objective"].as_str().unwrap_or_default(), 500).into();
    out["nodes"] = nodes.into();
    out["attempts"] = attempts.into();
    out["verification"] = verification.into();
    out["review"] = state["review"]["status"].clone();
    out["local_first"] = state["local_first_result"].clone();
    out["uncommitted"] = uncommitted.into();
    out["root"] = root.to_string_lossy().into_owned().into();
    out["changed"] = state["integration"]["changed"].clone();
    Ok(out)
}

/// The `run` arguments a request stands for.
fn arguments(request: &Value) -> Result<Vec<String>, Fail> {
    let text = |key: &str| match &request[key] {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    };
    let list = |key: &str| protocol::text_list(&request[key]);
    let truthy = |key: &str| match &request[key] {
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Number(n) => n.as_f64() != Some(0.0),
        _ => false,
    };
    let mut argv: Vec<String> = vec![
        "--quiet".into(),
        "--mode".into(),
        text("mode").unwrap_or_else(|| "auto".into()),
    ];
    let mut pair = |flag: &str, value: String| argv.extend([flag.to_owned(), value]);
    for (flag, key) in [
        ("--provider", "provider"),
        ("--model", "model"),
        ("--effort", "effort"),
        ("--strategy", "strategy"),
        ("--review", "review"),
        ("--agent", "agent"),
        ("--dirty", "dirty"),
        ("--budget", "budget"),
        ("--diagnostic", "diagnostic"),
        ("--graph", "graph"),
        ("--mock", "mock"),
        ("--max-objective", "max_objective"),
        ("--context-bytes", "context_bytes"),
        ("--max-tokens", "max_tokens"),
    ] {
        if let Some(value) = text(key) {
            pair(flag, value);
        }
    }
    for (flag, key) in [
        ("--file", "files"),
        ("--context", "context"),
        ("--verify", "verify"),
        ("--repo", "repos"),
        ("--toolchain", "toolchains"),
        ("--verify-in", "verify_in"),
        ("--claude", "claude"),
        ("--spec", "spec_files"),
    ] {
        for value in list(key) {
            pair(flag, value);
        }
    }
    for (flag, key) in [
        ("--memory", "memory"),
        ("--collaborate", "collaborate"),
        ("--plan-only", "plan_only"),
        ("--share-relevant", "share_relevant"),
        ("--allow-paid", "allow_paid"),
        ("--retry-incomplete", "retry"),
        ("--repair", "repair"),
        ("--restart", "restart"),
        ("--migrate", "migrate"),
        ("--read-only", "read_only"),
        ("--task", "task"),
        ("--workspace", "workspace"),
        ("--local-first", "local_first"),
    ] {
        if truthy(key) {
            argv.push(flag.into());
        }
    }
    if let Some(resume) = text("resume") {
        argv.extend(["--resume".into(), resume]);
    } else {
        let prompt = request["prompt"]
            .as_str()
            .ok_or_else(|| invalid("Empty objective"))?;
        argv.extend(["--".into(), prompt.to_owned()]);
    }
    Ok(argv)
}

#[derive(Clone)]
struct Output(Arc<Mutex<std::io::Stdout>>);

impl Output {
    fn send(&self, value: &Value) {
        if let Ok(mut out) = self.0.lock() {
            let _ = writeln!(out, "{value}").and_then(|()| out.flush());
        }
    }

    fn event(&self, kind: &str, mut fields: Value) {
        fields["event"] = kind.into();
        self.send(&fields);
    }
}

struct Service {
    out: Output,
    codex: Option<String>,
    started: Instant,
    /// The process ID of the running task, or zero.
    child: Arc<AtomicU32>,
    task: Option<thread::JoinHandle<()>>,
}

/// Forwards a child task's frames and reports how it ended.
fn watch(mut child: std::process::Child, out: &Output) {
    let errors = child.stderr.take();
    let frames = out.clone();
    let reader = thread::spawn(move || {
        let mut messages = Vec::new();
        for line in BufReader::new(
            errors
                .map(|e| Box::new(e) as Box<dyn Read + Send>)
                .unwrap_or_else(|| Box::new(std::io::empty())),
        )
        .lines()
        .map_while(Result::ok)
        {
            match line.strip_prefix(FRAME) {
                Some(frame) => {
                    if let Ok(value) = serde_json::from_str::<Value>(frame) {
                        frames.send(&value);
                    }
                }
                None => messages.push(line),
            }
        }
        messages
    });
    let mut report = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_string(&mut report);
    }
    let status = child.wait();
    let messages = reader.join().unwrap_or_default();
    match serde_json::from_str::<Value>(&report) {
        Ok(result) if result["id"].is_string() => {
            out.event(
                "task-result",
                json!({"result": pick(&result, &["id", "status", "strategy"]),
                    "error": result["error"], "branch": result["branch"]}),
            );
        }
        _ => {
            let message = messages
                .iter()
                .rev()
                .find_map(|l| l.strip_prefix("AutoRouter Fusion: "))
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    let code = status.ok().and_then(|s| s.code());
                    match code {
                        Some(130) => "Interrupted; the task is paused".into(),
                        _ => "The task process ended without a result".into(),
                    }
                });
            out.event(
                "task-result",
                json!({"result": null, "error": message, "limited": false}),
            );
        }
    }
}

impl Service {
    fn running(&self) -> bool {
        self.task.as_ref().is_some_and(|t| !t.is_finished())
    }

    fn hello(&self) -> Value {
        let root = repository().ok();
        let line = |args: &[&str]| {
            let text = git::git(Path::new("."), args).ok()?;
            let text = String::from_utf8_lossy(&text).trim().to_owned();
            (!text.is_empty()).then_some(text)
        };
        let repo = root.is_some();
        let integrations: Map<String, Value> = PROVIDERS
            .iter()
            .map(|p| ((*p).to_owned(), integration(p).into()))
            .collect();
        json!({"version": env!("CARGO_PKG_VERSION").replace("-rc.", "rc"),
            "cwd": std::env::current_dir().ok(), "repository": root,
            "head": if repo { line(&["rev-parse", "--short", "HEAD"]) } else { None },
            "branch": if repo { line(&["branch", "--show-current"]) } else { None },
            "modes": ["eco", "auto", "turbo", "deep", "manual"], "providers": PROVIDERS,
            "strategies": ["single", "delegated", "parallel", "consensus"], "efforts": EFFORTS,
            "integration": integrations, "pid": std::process::id(),
            "limits": {"objective": 262_144, "objective_hard": 1_048_576,
                "context_bytes": 48_000, "context_hard": 1_000_000, "tokens": 40_000}})
    }

    fn probe(&self, name: String) {
        let (out, codex) = (self.out.clone(), self.codex.clone());
        thread::spawn(move || probe(&out, &name, codex));
    }

    fn providers(&self, request: &Value) -> Value {
        let mut names = protocol::text_list(&request["names"]);
        if names.is_empty() {
            names = PROVIDERS.map(str::to_owned).to_vec();
        }
        for name in names.iter().filter(|n| PROVIDERS.contains(&n.as_str())) {
            self.probe(name.clone());
        }
        json!({"probing": names})
    }

    fn ask(&self, request: &Value) -> Result<Value, Fail> {
        let text = request["prompt"].as_str().unwrap_or_default().trim();
        if protocol::secret(text) {
            return Err(invalid(
                "The message looks like it contains a credential; not sent",
            ));
        }
        if !protocol::text_list(&request["spec_files"]).is_empty() || text.is_empty() {
            return Ok(json!({"reply": null}));
        }
        Ok(json!({"reply": admit::converse(&repository()?, text)?}))
    }

    fn run(&mut self, request: &Value) -> Result<Value, Fail> {
        if self.running() {
            return Err(invalid("A task is already running; interrupt it first"));
        }
        let prompt = request["prompt"].as_str().unwrap_or_default().trim();
        let resume = request["resume"].as_str().is_some_and(|r| !r.is_empty());
        let has = |key: &str| !protocol::text_list(&request[key]).is_empty();
        if prompt.is_empty() && !resume && !has("verify") && !has("spec_files") {
            return Err(invalid("Empty objective"));
        }
        if protocol::secret(prompt) {
            return Err(invalid(
                "The objective looks like it contains a credential; not sent",
            ));
        }
        let mut request = request.clone();
        request["prompt"] = prompt.into();
        // Sticky interface settings (files, checks) never turn a question into a task.
        let task = request["task"] == true;
        if !resume && !task && !prompt.is_empty() && !has("spec_files") {
            let (reply, read_only) = admit::gate(&repository()?, prompt)?;
            if let Some(reply) = reply {
                self.out.event(
                    "task-result",
                    json!({"result": null, "error": null, "reply": reply}),
                );
                return Ok(json!({"started": false, "reply": reply}));
            }
            if read_only && !has("files") {
                request["read_only"] = true.into();
            }
        }
        let argv = arguments(&request)?;
        self.out
            .send(&json!({"event": "log", "level": "info", "text": "task starting"}));
        self.ensure_local(&request)?;
        let child = Command::new(std::env::current_exe().map_err(runtime)?)
            .arg("run")
            .args(&argv)
            .env(EVENTS, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(runtime)?;
        self.child.store(child.id(), Ordering::SeqCst);
        let (out, pid) = (self.out.clone(), self.child.clone());
        self.task = Some(thread::spawn(move || {
            watch(child, &out);
            pid.store(0, Ordering::SeqCst);
        }));
        Ok(json!({"started": true}))
    }

    /// Starts the optional local worker only when this task could route to it.
    fn ensure_local(&self, request: &Value) -> Result<(), Fail> {
        let config = admit::configuration()?;
        let provider = request["provider"].as_str().unwrap_or_default();
        let wants = provider == "local"
            || (provider.is_empty()
                && request["mock"].as_str().is_none_or(str::is_empty)
                && config["local"].is_string());
        let resumed =
            request["resume"].as_str().is_some_and(|r| !r.is_empty()) && request["restart"] != true;
        let disabled = protocol::text_list(&config["disabled"]).contains(&"local".to_owned());
        if !wants || resumed || disabled {
            return Ok(());
        }
        let status = local::status()?;
        if status["state"] != "ready" {
            self.out
                .event("local", json!({"status": status, "busy": "start"}));
            start_local(&self.out);
        }
        Ok(())
    }

    fn logs(&self, request: &Value) -> Result<Value, Fail> {
        let directory = task_directory(&repository()?, request["task"].as_str().unwrap_or(""))?;
        let mut paths: Vec<PathBuf> = fs::read_dir(&directory)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let name = p.file_name().unwrap_or_default().to_string_lossy();
                name.starts_with("verify-") && name.ends_with(".log")
            })
            .collect();
        paths.sort();
        let logs: Vec<Value> = paths
            .iter()
            .take(6)
            .map(|path| {
                let text = String::from_utf8_lossy(&fs::read(path).unwrap_or_default()).into_owned();
                let skip = text.chars().count().saturating_sub(3000);
                let tail: String = text.chars().skip(skip).collect();
                json!({"name": path.file_name().unwrap_or_default().to_string_lossy(), "tail": tail})
            })
            .collect();
        Ok(logs.into())
    }

    fn control(request: &Value) -> Result<Value, Fail> {
        let root = repository()?;
        let id = request["task"].as_str().unwrap_or("");
        let task = load(&root, id)?;
        let action = request["operation"].as_str().unwrap_or("cancel");
        if !["pause", "cancel", "redirect"].contains(&action) {
            return Err(invalid("Unknown operation"));
        }
        let text = request["text"].as_str().unwrap_or_default();
        let length = text.chars().count();
        if action == "redirect" && (!(1..=1200).contains(&length) || protocol::secret(text)) {
            return Err(invalid("Supply a bounded redirect without credentials"));
        }
        let wanted = request["node"].as_str().filter(|n| !n.is_empty());
        let directory = task_directory(&root, id)?;
        let mut nodes = Vec::new();
        for attempt in &task.attempts {
            let node = attempt
                .rest
                .get("node")
                .and_then(Value::as_str)
                .unwrap_or("");
            if attempt.status.as_str() != "active" || wanted.is_some_and(|w| w != node) {
                continue;
            }
            if node.contains('/') {
                return Err(invalid("Invalid task node"));
            }
            let generation = attempt.rest.get("generation").cloned().unwrap_or_default();
            let body = json!({"action": action, "text": text, "generation": generation});
            atomic(
                &directory.join(format!("control-{node}.json")),
                body.to_string().as_bytes(),
            )?;
            nodes.push(node.to_owned());
        }
        if nodes.is_empty() {
            return Err(invalid("No active worker matches"));
        }
        Ok(json!({"queued": action, "nodes": nodes}))
    }

    fn history(&self, request: &Value) -> Result<Value, Fail> {
        let root = repository()?;
        let limit = request["limit"].as_u64().unwrap_or(30).min(1000) as u32;
        let tasks = recent(&root, limit)?;
        let shown: Result<Vec<Value>, Fail> = tasks.iter().map(|t| snapshot(t, &root)).collect();
        Ok(shown?.into())
    }

    fn task(&self, request: &Value) -> Result<Value, Fail> {
        let root = repository()?;
        let id = request["task"].as_str().unwrap_or("");
        let store = super::open_store(&root).map_err(runtime)?;
        let task = store.get(id).map_err(|e| invalid(e.to_string()))?;
        let events: Vec<Value> = store
            .events(id, 200)
            .map_err(runtime)?
            .into_iter()
            .map(|(seq, time, kind)| json!({"seq": seq, "time": time, "kind": kind}))
            .collect();
        let report = task.report(super::claude_installed()).map_err(runtime)?;
        Ok(json!({"task": snapshot(&task, &root)?, "events": events,
                  "report": report["usage_total"]}))
    }

    fn diff(&self, request: &Value) -> Result<Value, Fail> {
        let root = repository()?;
        let task = load(&root, request["task"].as_str().unwrap_or(""))?;
        let field = |key: &str| task.rest.get(key).and_then(Value::as_str);
        let Some(branch) = field("branch") else {
            return Ok(
                json!({"text": "", "note": "This task has not published a verified branch."}),
            );
        };
        let base = field("base").unwrap_or_default();
        // A branch that has since been removed shows as an empty diff.
        let args = ["diff", "--no-color", "--no-ext-diff", base, branch];
        let out = git::run_git(&root, &args, None, false)?.stdout;
        let text = String::from_utf8_lossy(&out[..out.len().min(400_000)]).into_owned();
        Ok(json!({"text": text, "branch": branch, "truncated": out.len() > 400_000}))
    }

    fn working_diff(&self) -> Result<Value, Fail> {
        let args = ["diff", "--no-color", "--no-ext-diff", "HEAD"];
        let out = git::run_git(Path::new("."), &args, None, false)?.stdout;
        let text = String::from_utf8_lossy(&out[..out.len().min(400_000)]).into_owned();
        Ok(json!({"text": text}))
    }

    fn connect(&self, request: &Value) -> Result<Value, Fail> {
        let name = request["provider"].as_str().unwrap_or_default();
        if !["local", "anthropic", "openai"].contains(&name) {
            return Err(invalid("Unknown provider"));
        }
        let disconnect = request["action"] == "disconnect";
        if name == "openai" && !disconnect {
            return Err(invalid(
                "Sign in with the official client: run `codex login` in another terminal",
            ));
        }
        let url = request["url"].as_str().filter(|u| !u.is_empty());
        let result = admit::connection(name, disconnect, url)?;
        self.probe(name.to_owned());
        Ok(result)
    }

    fn local(&self, request: &Value) -> Result<Value, Fail> {
        match request["action"].as_str().unwrap_or("status") {
            "status" => local::status(),
            "capabilities" => local::capabilities(),
            "configure" => local::configure(request),
            action @ ("start" | "stop") => {
                let (out, action, codex) =
                    (self.out.clone(), action.to_owned(), self.codex.clone());
                let accepted = action.clone();
                thread::spawn(move || {
                    if let Ok(status) = local::status() {
                        out.event("local", json!({"status": status, "busy": action}));
                    }
                    if action == "start" {
                        start_local(&out);
                    } else {
                        report_local(&out, local::stop());
                    }
                    probe(&out, "local", codex);
                });
                Ok(json!({"accepted": accepted}))
            }
            _ => Err(invalid("Unknown local action")),
        }
    }

    fn assign(&self, request: &Value) -> Result<Value, Fail> {
        let root = repository()?;
        let id = request["task"].as_str().unwrap_or("");
        let node = request["node"].as_str().unwrap_or("");
        let store = super::open_store(&root).map_err(runtime)?;
        let task = store.get(id).map_err(|e| invalid(e.to_string()))?;
        let status = task
            .nodes
            .get(node)
            .map_or("", |n| n["status"].as_str().unwrap_or(""));
        if !["pending", "blocked", "running"].contains(&status) {
            return Err(invalid("Choose an unfinished subtask"));
        }
        store
            .assign(id, node, "anthropic", super::run::now())
            .map_err(|e| invalid(e.to_string()))?;
        Ok(json!({"task": id, "node": node, "provider": "anthropic", "status": "awaiting-user"}))
    }

    fn assignments(&self, request: &Value) -> Result<Value, Fail> {
        let store = super::open_store(&repository()?).map_err(runtime)?;
        let task = request["task"].as_str().filter(|t| !t.is_empty());
        Ok(store.assignments(task).map_err(runtime)?.into())
    }

    fn workspace(request: &Value) -> Result<Value, Fail> {
        let root = repository()?;
        if let Some(action) = request["action"].as_str().filter(|a| !a.is_empty()) {
            workspace::update(
                &root,
                &state_root(&root)?,
                action,
                request["name"].as_str().unwrap_or("main"),
                &protocol::text_list(&request["values"]),
            )?;
        }
        let tasks: Result<Vec<Value>, Fail> = recent(&root, 20)?
            .iter()
            .map(|t| {
                let repos = t.rest.get("repos").cloned().unwrap_or(json!({}));
                Ok(json!({"id": t.id, "status": t.status.as_str(), "repos": repos}))
            })
            .collect();
        workspace::describe(&root, &tasks?)
    }

    fn publication(request: &Value) -> Result<Value, Fail> {
        let root = repository()?;
        let journal =
            task_directory(&root, request["task"].as_str().unwrap_or(""))?.join("publication.json");
        if !journal.is_file() {
            return Err(invalid("This task has not started publication"));
        }
        match request["action"].as_str().unwrap_or("show") {
            "rollback" => git::rollback(&journal),
            "recover" => Ok(json!({"branches": git::recover(&journal)?})),
            _ => serde_json::from_slice(&fs::read(&journal).map_err(runtime)?)
                .map_err(|e| invalid(e.to_string())),
        }
    }

    fn memory(&self, request: &Value) -> Result<Value, Fail> {
        let query = request["query"].as_str().unwrap_or_default().trim();
        let folder = request["folder"].as_str().unwrap_or_default();
        admit::memory(query, folder)
    }

    fn operation(&mut self, request: &Value) -> Result<Value, Fail> {
        match request["op"].as_str().unwrap_or_default() {
            "hello" => Ok(self.hello()),
            "providers" => Ok(self.providers(request)),
            "ask" => self.ask(request),
            "run" => self.run(request),
            "logs" => self.logs(request),
            "control" => Self::control(request),
            "history" => self.history(request),
            "task" => self.task(request),
            "diff" => self.diff(request),
            "working-diff" | "working_diff" => self.working_diff(),
            "connect" => self.connect(request),
            "local" => self.local(request),
            "assign" => self.assign(request),
            "assignments" => self.assignments(request),
            "workspace" => Self::workspace(request),
            "publication" => Self::publication(request),
            "memory" => self.memory(request),
            "ping" => {
                let uptime = (self.started.elapsed().as_secs_f64() * 10.0).round() / 10.0;
                Ok(json!({"uptime": uptime}))
            }
            _ => Err(invalid("Unknown op")),
        }
    }
}

fn report_local(out: &Output, result: Result<Value, Fail>) {
    match result {
        Ok(status) => out.event("local", json!({"status": status})),
        Err(error) => out.event(
            "local",
            json!({"status": local::status().unwrap_or_default(), "error": error.to_string()}),
        ),
    }
}

fn start_local(out: &Output) {
    let result = local::start(false);
    if let Ok(Some(url)) = result.as_ref().map(|r| r["endpoint"].as_str())
        && let Err(error) = admit::connection("local", false, Some(url))
    {
        out.event("local", json!({"error": error.to_string()}));
    }
    report_local(out, result);
}

fn probe(out: &Output, name: &str, codex: Option<String>) {
    out.event(
        "provider",
        json!({"name": name, "status": {"connection": "probing"},
               "integration": integration(name)}),
    );
    let started = Instant::now();
    if name == "local"
        && let Ok(status) = local::status()
    {
        out.event("local", json!({"status": status}));
    }
    let mut status = admit::probe(name, codex);
    status["probe_ms"] = (started.elapsed().as_millis() as u64).into();
    let unavailable = status["connection"].is_null() || status["connection"] == "unavailable";
    if name == "local" && unavailable {
        status["can_start"] = local::can_start().into();
    }
    out.event(
        "provider",
        json!({"name": name, "status": status, "integration": integration(name)}),
    );
}

/// Serves the protocol until the frontend closes standard input. A running task is then
/// interrupted, which checkpoints it as paused.
/// The administration commands the terminal and the shell share. `None` leaves a form to the
/// compatibility implementation: sign-in flows and anything that could enable paid inference.
pub fn admin(action: &str, args: &[String]) -> Option<Result<Value, Fail>> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    if words
        .iter()
        .any(|w| w.starts_with('-') && action != "connect")
    {
        return None;
    }
    match (action, words.as_slice()) {
        ("control", [task, node, operation, rest @ ..]) if rest.len() <= 1 => Some(direct(
            task,
            node,
            operation,
            rest.first().copied().unwrap_or_default(),
        )),
        ("publication", [task, rest @ ..]) if rest.len() <= 1 => {
            let operation = rest.first().copied().unwrap_or("show");
            if !["show", "recover", "rollback"].contains(&operation) {
                return None;
            }
            Some(locked(task, || {
                Service::publication(&json!({"task": task, "action": operation}))
            }))
        }
        ("fusion-workspace", ["show"]) => Some(Service::workspace(&json!({}))),
        ("fusion-workspace", ["dirty", values @ ..]) => Some(Service::workspace(
            &json!({"action": "dirty", "values": values.iter().take(1).collect::<Vec<_>>()}),
        )),
        (
            "fusion-workspace",
            [
                op @ ("add-repo" | "remove-repo" | "toolchain" | "verify"),
                name,
                values @ ..,
            ],
        ) => {
            if *op == "add-repo" && values.len() != 1 {
                return Some(Err(invalid("Use add-repo NAME PATH")));
            }
            let values = if *op == "verify" && !values.is_empty() {
                vec![values.join(" ")]
            } else {
                values.iter().map(|v| (*v).to_owned()).collect()
            };
            Some(Service::workspace(
                &json!({"action": op, "name": name, "values": values}),
            ))
        }
        ("disconnect", []) => Some(admit::connection("openai", true, None)),
        ("disconnect", [name @ ("openai" | "anthropic" | "local")]) => {
            Some(admit::connection(name, true, None))
        }
        ("connect", ["local", "--url", url]) => Some(admit::connection("local", false, Some(url))),
        _ => None,
    }
}

fn locked(task: &str, operation: impl FnOnce() -> Result<Value, Fail>) -> Result<Value, Fail> {
    let directory = task_directory(&repository()?, task)?;
    if !directory.join("publication.json").is_file() {
        return Err(invalid("This task has not started publication"));
    }
    let _lock = admit::task_lock(&directory)?;
    operation()
}

/// `autorouter control`: queues an instruction for one active worker.
fn direct(task: &str, node: &str, operation: &str, text: &str) -> Result<Value, Fail> {
    let root = repository()?;
    let state = load(&root, task)?;
    let directory = task_directory(&root, task)?;
    let inactive = || invalid("The selected provider task is not active");
    let attempt = state
        .attempts
        .iter()
        .rev()
        .find(|a| {
            a.status.as_str() == "active"
                && a.rest.get("node").and_then(Value::as_str) == Some(node)
        })
        .ok_or_else(inactive)?;
    if state.status.as_str() != "running" || node.contains('/') {
        return Err(inactive());
    }
    if !["pause", "cancel", "redirect"].contains(&operation) {
        return Err(invalid("Unknown operation"));
    }
    if operation == "redirect" {
        let transport = state.rest.get("transport").and_then(Value::as_str);
        if attempt.provider != "openai" || transport != Some("app-server") {
            return Err(invalid(
                "Live redirection requires an active Codex App Server turn",
            ));
        }
        if !(1..=1200).contains(&text.chars().count()) || protocol::secret(text) {
            return Err(invalid("Supply a bounded redirect without credentials"));
        }
    }
    let generation = attempt.rest.get("generation").cloned().unwrap_or_default();
    let body = json!({"action": operation, "text": text, "generation": generation});
    atomic(
        &directory.join(format!("control-{node}.json")),
        body.to_string().as_bytes(),
    )?;
    Ok(json!({"queued": operation, "node": node}))
}

pub fn serve(codex: Option<String>) {
    let out = Output(Arc::new(Mutex::new(std::io::stdout())));
    let mut service = Service {
        out: out.clone(),
        codex,
        started: Instant::now(),
        child: Arc::default(),
        task: None,
    };
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        if line.trim().is_empty() {
            continue;
        }
        let request: Value = serde_json::from_str(&line).unwrap_or_default();
        let id = request["id"].clone();
        match service.operation(&request) {
            Ok(data) => out.send(&json!({"id": id, "ok": true, "data": data})),
            Err(error) => out.send(&json!({"id": id, "ok": false, "error": error.to_string()})),
        }
    }
    let pid = service.child.load(Ordering::SeqCst);
    if let Some(pid) = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::INT);
    }
    if let Some(task) = service.task.take() {
        let _ = task.join();
    }
}
