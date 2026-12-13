//! Native Fusion commands. Anything not handled here still runs in Python.

use autorouter_core::{
    Result,
    task::{Store, Task},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    os::unix::{ffi::OsStrExt, ffi::OsStringExt, fs::DirBuilderExt},
    path::{Path, PathBuf},
};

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
