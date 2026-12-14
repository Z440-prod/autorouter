//! Native Fusion commands and execution. Anything not handled here still runs in Python.

pub mod admit;
pub mod git;
pub mod hosts;
pub mod knowledge;
pub mod local;
pub mod ops;
pub mod protocol;
pub mod provider;
mod record;
pub mod run;
pub mod service;
mod stdlib;
pub mod toolchain;
pub mod workbench;
pub mod workspace;

use autorouter_core::{
    Result,
    task::{Store, Task},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{Read, Write},
    os::unix::{ffi::OsStrExt, ffi::OsStringExt, fs::DirBuilderExt},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock, atomic::AtomicBool, atomic::Ordering},
    time::Duration,
};

/// Why a task stopped. Provider problems and interrupts pause it; the rest fail it.
#[derive(Debug)]
pub enum Fail {
    Provider(String),
    Invalid(String),
    Runtime(String),
    Interrupted,
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Provider(m) | Self::Invalid(m) | Self::Runtime(m) => f.write_str(m),
            Self::Interrupted => f.write_str("Interrupted by operator"),
        }
    }
}

impl std::error::Error for Fail {}

static INTERRUPT: OnceLock<Arc<AtomicBool>> = OnceLock::new();

fn interrupted() -> bool {
    INTERRUPT.get().is_some_and(|f| f.load(Ordering::Relaxed))
}

fn sha256(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn milliseconds(elapsed: Duration) -> f64 {
    (elapsed.as_secs_f64() * 1000.0).round() / 1000.0
}

/// Writes through a synced temporary file so a crash never leaves half a file.
fn atomic(path: &Path, content: &[u8]) -> std::result::Result<(), Fail> {
    let fail = |e: std::io::Error| Fail::Runtime(e.to_string());
    let directory = path.parent().unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(directory).map_err(fail)?;
    file.write_all(content).map_err(fail)?;
    file.as_file().sync_all().map_err(fail)?;
    file.persist(path).map_err(|e| fail(e.error))?;
    Ok(())
}

/// Records SIGINT and SIGTERM so that a run can checkpoint before it exits.
pub fn watch_signals() {
    let flag = Arc::new(AtomicBool::new(false));
    for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        // Registration only fails for signals that cannot be caught.
        let _ = signal_hook::flag::register(signal, flag.clone());
    }
    let _ = INTERRUPT.set(flag);
}

/// An admitted task and what is needed to run it.
pub struct Orchestration {
    pub root: PathBuf,
    pub directory: PathBuf,
    pub task: Task,
    pub statuses: Value,
    /// How each provider thread builds its adapter, in discovery order.
    pub specs: Vec<Value>,
    pub knowledge: Vec<Value>,
    pub harness: String,
    pub quiet: bool,
    pub split: bool,
    pub plan_only: bool,
}

/// Runs an admitted task to its next checkpoint.
pub fn orchestrate(order: Orchestration) -> Result<()> {
    let circuit = workspace_dir(&order.root)?
        .parent()
        .and_then(Path::parent)
        .ok_or("Invalid state directory")?
        .join("fusion-providers");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&order.directory)?;
    let store = open_store(&order.root)?;
    let (send, events) = std::sync::mpsc::channel();
    let signals = Arc::new(provider::Signals::default());
    let providers = order
        .specs
        .iter()
        .map(|spec| {
            let name = spec["name"].as_str().unwrap_or_default().to_owned();
            let worker = provider::Worker::start(
                name.clone(),
                spec.clone(),
                order.directory.clone(),
                circuit.clone(),
                send.clone(),
                signals.clone(),
            );
            (name, worker)
        })
        .collect();
    drop(send);
    let mut run = run::Run::new(
        order.root,
        order.directory,
        store,
        order.task,
        order.statuses,
        providers,
        events,
        order.harness,
        order.quiet,
        order.knowledge,
        signals,
    )?;
    run.split = order.split;
    let (root, id) = (run.root.clone(), run.task.id.clone());
    run.execute(order.plan_only)?;
    learn(&root, &id);
    Ok(())
}

/// Saves the receipt of verified, non-trivial work to the vault the operator granted to this
/// repository. Without that grant, or with the context policy off, nothing is written.
fn learn(root: &Path, id: &str) {
    let worth_keeping = open_store(root)
        .and_then(|store| store.get(id))
        .is_ok_and(|task| {
            task.status.as_str() == "verified"
                && task
                    .rest
                    .get("context_policy")
                    .and_then(|policy| policy["depth"].as_str())
                    .is_some_and(|depth| depth != "quick")
        });
    if worth_keeping && crate::context::enabled() {
        // A missing grant is the common case, and a note is never worth failing a finished task.
        let _ = ops::save_note(root, id);
    }
}

/// Whether the operator granted this repository's notes to the provider's host.
pub(crate) fn memory_granted(root: &Path, provider: &str) -> bool {
    let host = if provider == "anthropic" {
        "claude-code"
    } else {
        "codex"
    };
    profile(root).is_some_and(|p| {
        p["root"].as_str() == root.to_str()
            && p["vault"].as_str().is_some_and(|v| !v.is_empty())
            && protocol::text_list(&p["hosts"]).iter().any(|h| h == host)
    })
}

/// Notes matching a query, judged against the checkout.
pub(crate) fn recall_notes(
    root: &Path,
    provider: &str,
    query: &str,
) -> Result<Vec<serde_json::Value>> {
    admit::notes(root, provider, query).map_err(|e| e.to_string().into())
}

/// Judges notes again; those that are gone, foreign or superseded are dropped.
pub(crate) fn rejudge(
    root: &Path,
    notes: Vec<serde_json::Value>,
) -> Result<Vec<serde_json::Value>> {
    if notes.is_empty() {
        return Ok(notes);
    }
    let vault = profile(root)
        .and_then(|p| p["vault"].as_str().map(PathBuf::from))
        .ok_or("No vault is granted")?;
    let identity = format!("{:x}", Sha256::digest(vault.as_os_str().as_bytes()));
    let database = workspace_dir(root)?.join(format!("{identity}.sqlite"));
    let mut memory = autorouter_core::memory::Memory::open(&vault, &database)?;
    memory.ensure_current()?;
    let judged = autorouter_core::validity::judge(&memory, root, notes)?;
    Ok(autorouter_core::validity::select(judged))
}

/// The workspace settings the operator saved for this repository.
pub(crate) fn profile(root: &Path) -> Option<serde_json::Value> {
    let path = workspace_dir(root).ok()?.join("profile.json");
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// What a task was given: its policy record and the measured parts of every provider turn.
pub(crate) fn context_receipt(root: &Path, id: &str) -> Result<serde_json::Value> {
    if !task_id(id) {
        return Err("Invalid Fusion task ID".into());
    }
    let task = open_store(root)?.get(id)?;
    let turns: Vec<Value> = task
        .attempts
        .iter()
        .map(|a| {
            let mut context = a.rest.get("context").cloned().unwrap_or(Value::Null);
            if let Some(context) = context.as_object_mut() {
                context.shift_remove("items");
            }
            json!({"node": a.rest.get("node"), "provider": a.provider, "context": context})
        })
        .collect();
    Ok(json!({"task": task.id, "status": task.status.as_str(),
        "policy": task.rest.get("context_policy"), "turns": turns}))
}

/// Executes a task admitted by the compatibility backend, described on standard input.
pub fn execute() -> Result<Value> {
    watch_signals();
    let mut input = Vec::new();
    std::io::stdin().take(4_000_000).read_to_end(&mut input)?;
    let request: Value = serde_json::from_slice(&input)?;
    let root = PathBuf::from(request["root"].as_str().ok_or("Missing root")?);
    let id = request["task"].as_str().ok_or("Missing task")?;
    if !task_id(id) {
        return Err("Invalid Fusion task ID".into());
    }
    let directory = workspace_dir(&root)?.join("fusion").join(id);
    let task = open_store(&root)?.get(id)?;
    orchestrate(Orchestration {
        directory,
        task,
        statuses: request["statuses"].clone(),
        specs: request["providers"].as_array().cloned().unwrap_or_default(),
        knowledge: request["knowledge"].as_array().cloned().unwrap_or_default(),
        harness: request["harness"].as_str().unwrap_or_default().to_owned(),
        quiet: request["quiet"] == true,
        split: request["split"] == true,
        plan_only: request["planOnly"] == true,
        root,
    })?;
    Ok(json!({"outcome": "finished"}))
}

/// The reading commands this binary answers itself.
/// Drives the workbench with a given call sequence (request on stdin). The tool contract tests
/// compare this with the Python workbench; it runs commands only inside the same sandbox.
pub fn tools() -> Result<Value> {
    let mut input = Vec::new();
    std::io::stdin().take(4_000_000).read_to_end(&mut input)?;
    let request: Value = serde_json::from_slice(&input)?;
    let text = |key: &str| {
        request[key]
            .as_str()
            .ok_or_else(|| format!("Missing {key}"))
    };
    let directory = PathBuf::from(text("directory")?);
    let mut repos = Vec::new();
    let mut origins = std::collections::BTreeMap::new();
    for item in request["repos"].as_array().into_iter().flatten() {
        let field = |key: &str| item[key].as_str().ok_or_else(|| format!("Missing {key}"));
        let path = PathBuf::from(field("path")?);
        repos.push((
            field("name")?.to_owned(),
            git::Project::new(&path, field("base")?)?,
        ));
        origins.insert(field("name")?.to_owned(), path.display().to_string());
    }
    let list = |key: &str| protocol::text_list(&request[key]);
    let mut bench = workbench::Workbench::new(
        repos,
        &directory,
        &PathBuf::from(text("stateRoot")?),
        workbench::Options {
            writable: list("writable"),
            rules: list("rules"),
            toolchains: request["toolchains"]
                .as_object()
                .cloned()
                .unwrap_or_default(),
            origins,
            persist: true,
        },
    )?;
    let set = |key: &str| request[key].as_u64();
    bench.read_only = request["readOnly"] == true;
    bench.max_calls = set("maxCalls").unwrap_or(150);
    bench.max_files = set("maxFiles").unwrap_or(60) as usize;
    bench.output_limit = set("outputLimit").unwrap_or(8000) as usize;
    let mut results = Vec::new();
    for call in request["calls"].as_array().into_iter().flatten() {
        let (ok, text) = bench.call(
            call["tool"].as_str().unwrap_or_default(),
            &call["args"],
            call["exhausted"] == true,
            call["pressure"] == true,
        )?;
        results.push(json!([ok, text]));
    }
    Ok(json!({
        "specs": workbench::specs(),
        "results": results,
        "overlay": bench.overlay,
        "changed": bench.changed_json(),
        "orientation": bench.orientation()?,
        "small": bench.small_sources()?,
        "withheld": bench.withheld,
    }))
}

pub fn handles(action: &str, args: &[String]) -> bool {
    if env::var_os("AUTOROUTER_NATIVE_FUSION").is_some_and(|v| v == "0") {
        return false;
    }
    match (action, args) {
        ("status", [task]) => task_id(task),
        ("fusion-history", []) => true,
        _ => false,
    }
}

fn task_id(task: &str) -> bool {
    task.len() == 24 && task.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn repository() -> Result<PathBuf> {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr)
            .trim()
            .to_owned()
            .into());
    }
    let mut path = output.stdout;
    while path.last() == Some(&b'\n') {
        path.pop();
    }
    Ok(fs::canonicalize(std::ffi::OsString::from_vec(path))?)
}

/// The same per-workspace directory the Python orchestrator uses.
fn workspace_dir(root: &Path) -> Result<PathBuf> {
    let base = match env::var_os("AUTOROUTER_HOME").filter(|v| !v.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(env::var_os("HOME").ok_or("HOME is not set")?)
            .join(".local/state/autorouter"),
    };
    let identity = format!("{:x}", Sha256::digest(root.as_os_str().as_bytes()));
    Ok(base.join("workspaces").join(identity))
}

fn open_store(root: &Path) -> Result<Store> {
    let directory = workspace_dir(root)?.join("fusion");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)?;
    // Lets a session in another folder be told where its handoffs wait.
    let marker = directory.join("root");
    if !marker.is_file() {
        fs::write(marker, root.as_os_str().as_bytes())?;
    }
    Store::open(&directory.join("tasks.sqlite"))
}

pub(crate) fn claude_installed() -> bool {
    env::var_os("PATH").is_some_and(|path| {
        env::split_paths(&path).any(|directory| {
            use std::os::unix::fs::PermissionsExt;
            fs::metadata(directory.join("claude"))
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
    })
}

pub fn run(action: &str, args: &[String]) -> Result<Value> {
    let store = open_store(&repository()?)?;
    let report = |task: Task| task.report(claude_installed());
    match (action, args) {
        ("status", [task]) => report(store.get(task)?),
        _ => store
            .recent(20)?
            .into_iter()
            .map(report)
            .collect::<Result<Vec<_>>>()
            .map(Value::from),
    }
}
