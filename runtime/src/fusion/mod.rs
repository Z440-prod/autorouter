//! Native Fusion commands and execution. Anything not handled here still runs in Python.

mod git;
mod protocol;
mod provider;
mod run;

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

/// Executes an admitted task described on standard input and reports how it ended.
pub fn execute() -> Result<Value> {
    let flag = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGINT, flag.clone())?;
    signal_hook::flag::register(signal_hook::consts::SIGTERM, flag.clone())?;
    let _ = INTERRUPT.set(flag);
    let mut input = Vec::new();
    std::io::stdin().take(4_000_000).read_to_end(&mut input)?;
    let request: Value = serde_json::from_slice(&input)?;
    let root = PathBuf::from(request["root"].as_str().ok_or("Missing root")?);
    let id = request["task"].as_str().ok_or("Missing task")?;
    if !task_id(id) {
        return Err("Invalid Fusion task ID".into());
    }
    let workspace = workspace_dir(&root)?;
    let directory = workspace.join("fusion").join(id);
    let circuit = workspace
        .parent()
        .and_then(Path::parent)
        .ok_or("Invalid state directory")?
        .join("fusion-providers");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)?;
    let store = open_store(&root)?;
    let task = store.get(id)?;
    let (send, events) = std::sync::mpsc::channel();
    let providers = request["providers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|spec| {
            let name = spec["name"].as_str().unwrap_or_default().to_owned();
            let worker = provider::Worker::start(
                name.clone(),
                spec.clone(),
                directory.clone(),
                circuit.clone(),
                send.clone(),
            );
            (name, worker)
        })
        .collect();
    drop(send);
    let run = run::Run::new(
        root,
        directory,
        store,
        task,
        request["statuses"].clone(),
        providers,
        events,
        request["harness"].as_str().unwrap_or_default().to_owned(),
        request["quiet"] == true,
    )?;
    let outcome = match run.execute(request["planOnly"] == true)? {
        run::Outcome::Finished => "finished",
        run::Outcome::Escalated => "escalated",
    };
    Ok(json!({"outcome": outcome}))
}

/// The reading commands this binary answers itself.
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

fn repository() -> Result<PathBuf> {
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

fn claude_installed() -> bool {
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
