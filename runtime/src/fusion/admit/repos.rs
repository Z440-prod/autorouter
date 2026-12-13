//! Operator-registered repositories and which revision of each a task sees. Ported from
//! `fusion_workspace.py` and `fusion_agent.repo_specs`: the user's repository is only ever read.

use super::{args, index::private_dir};
use crate::fusion::{Fail, git, protocol, toolchain, workspace_dir};
use serde_json::{Map, Value, json};
use std::{
    fs,
    io::Read,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

pub const MAIN: &str = "main";

fn runtime(error: impl std::fmt::Display) -> Fail {
    Fail::Runtime(error.to_string())
}

fn invalid(message: impl Into<String>) -> Fail {
    Fail::Invalid(message.into())
}

fn line(at: &Path, args: &[&str]) -> Result<String, Fail> {
    Ok(String::from_utf8_lossy(&git::git(at, args)?)
        .trim()
        .to_owned())
}

pub fn revision(at: &Path) -> Result<String, Fail> {
    git::head(at)
}

/// The saved registration of this workspace.
pub fn saved(root: &Path) -> Result<Value, Fail> {
    let mut data = json!({"repos": {}, "toolchains": {}, "verify": {}, "dirty": "ask"});
    let path = workspace_dir(root)
        .map_err(runtime)?
        .join("fusion-workspace.json");
    match fs::read(path) {
        Ok(raw) => {
            let found: Map<String, Value> =
                serde_json::from_slice(&raw).map_err(|e| invalid(e.to_string()))?;
            for (key, value) in found {
                data[key] = value;
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(runtime(error)),
    }
    Ok(data)
}

/// Merges the saved registration; anything given on the command line takes precedence.
pub fn apply(root: &Path, options: &mut args::Options) -> Result<(), Fail> {
    let data = saved(root)?;
    let entries = |key: &str| data[key].as_object().cloned().unwrap_or_default();
    let named: Vec<String> = options
        .repo
        .iter()
        .map(|item| item.split('=').next().unwrap_or("").to_owned())
        .collect();
    for (name, path) in entries("repos") {
        if !named.contains(&name) {
            options
                .repo
                .push(format!("{name}={}", path.as_str().unwrap_or("")));
        }
    }
    if options.toolchain.is_empty() {
        for (name, specs) in entries("toolchains") {
            options.toolchain.extend(
                protocol::text_list(&specs)
                    .iter()
                    .map(|spec| format!("{name}={spec}")),
            );
        }
    }
    let verify = entries("verify");
    if options.verify.is_empty() {
        for command in protocol::text_list(verify.get(MAIN).unwrap_or(&Value::Null)) {
            options.verify.push(args::split(&command).map_err(invalid)?);
        }
    }
    if options.verify_in.is_empty() {
        for (name, commands) in &verify {
            if name != MAIN {
                options.verify_in.extend(
                    protocol::text_list(commands)
                        .iter()
                        .map(|command| format!("{name}={command}")),
                );
            }
        }
    }
    if options.dirty == "ask" {
        options.dirty = data["dirty"].as_str().unwrap_or("ask").to_owned();
    }
    Ok(())
}

pub fn expand(text: &str) -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match (text.strip_prefix('~'), home) {
        (Some(""), Some(home)) => home,
        (Some(rest), Some(home)) if rest.starts_with('/') => home.join(&rest[1..]),
        _ => PathBuf::from(text),
    }
}

/// Additional repositories named as `NAME=PATH`. Nothing adjacent is ever assumed.
pub fn specs(items: &[String], primary: &Path) -> Result<Map<String, Value>, Fail> {
    let mut repos = Map::new();
    for item in items {
        let usage =
            || invalid("Use --repo NAME=PATH with a unique lowercase name other than 'main'");
        let (name, raw) = item.split_once('=').ok_or_else(usage)?;
        let valid = name.starts_with(|c: char| c.is_ascii_lowercase())
            && name.len() <= 32
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "_-".contains(c));
        if !valid || name == MAIN || repos.contains_key(name) {
            return Err(usage());
        }
        let expanded = expand(raw);
        let path = expanded
            .canonicalize()
            .or_else(|_| std::path::absolute(&expanded))
            .map_err(runtime)?;
        let top = if path.is_dir() {
            line(&path, &["rev-parse", "--show-toplevel"])?
        } else {
            String::new()
        };
        let top = Path::new(&top).canonicalize().unwrap_or_default();
        if top != path || path == primary {
            return Err(invalid(format!(
                "--repo {name} must be the root of a different Git repository"
            )));
        }
        repos.insert(
            name.into(),
            json!({"path": path.to_string_lossy(), "base": revision(&path)?}),
        );
    }
    if repos.len() > 4 {
        return Err(invalid("At most four additional repositories"));
    }
    Ok(repos)
}

/// Parses repeatable `[REPO=]VALUE` options.
pub fn scoped(
    items: &[String],
    repos: &Map<String, Value>,
    required: bool,
) -> Result<Vec<(String, Vec<String>)>, Fail> {
    let mut result: Vec<(String, Vec<String>)> = Vec::new();
    for item in items {
        let split = item
            .split_once('=')
            .filter(|(name, _)| *name == MAIN || repos.contains_key(*name));
        let (name, value) = match split {
            Some(split) => split,
            None if required => {
                return Err(invalid("Use NAME=VALUE with a registered repository name"));
            }
            None => (MAIN, item.as_str()),
        };
        if value.trim().is_empty() {
            return Err(invalid("Empty value"));
        }
        match result.iter_mut().find(|r| r.0 == name) {
            Some(entry) => entry.1.push(value.into()),
            None => result.push((name.into(), vec![value.into()])),
        }
    }
    Ok(result)
}

/// Scoped toolchain grants, each resolved now so that a bad one stops admission.
pub fn toolchains(
    items: &[String],
    repos: &Map<String, Value>,
    state_root: &Path,
) -> Result<Map<String, Value>, Fail> {
    let chosen = scoped(items, repos, false)?;
    for (_, specs) in &chosen {
        toolchain::resolve(specs, state_root)?;
    }
    Ok(chosen.into_iter().map(|(k, v)| (k, json!(v))).collect())
}

/// Modified, staged and untracked paths, without touching the user's index.
pub fn uncommitted(root: &Path) -> Result<Vec<String>, Fail> {
    let status = git::git(
        root,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain",
            "-z",
            "--untracked-files=all",
        ],
    )?;
    Ok(status
        .split(|&b| b == 0)
        .filter(|item| item.len() > 3 && item[2] == b' ')
        .map(|item| String::from_utf8_lossy(&item[3..]).into_owned())
        .collect())
}

/// Scans a file of any size; windows overlap so a credential on a boundary is still seen.
fn file_has_secret(path: &Path) -> Result<bool, Fail> {
    let mut stream = fs::File::open(path).map_err(runtime)?;
    let mut tail = Vec::new();
    loop {
        let mut chunk = Vec::new();
        (&mut stream)
            .take(1_000_000)
            .read_to_end(&mut chunk)
            .map_err(runtime)?;
        if chunk.is_empty() {
            return Ok(false);
        }
        let mut window = std::mem::take(&mut tail);
        window.extend_from_slice(&chunk);
        if protocol::secret(&String::from_utf8_lossy(&window)) {
            return Ok(true);
        }
        tail = chunk[chunk.len().saturating_sub(8192)..].to_vec();
    }
}

/// Commits the working tree into a private bare repository.
fn snapshot(root: &Path, store: &Path) -> Result<Map<String, Value>, Fail> {
    let head = revision(root)?;
    private_dir(store).map_err(runtime)?;
    let format = line(root, &["rev-parse", "--show-object-format"])?;
    git::git(
        store,
        &[
            "init",
            "--bare",
            "--template=",
            &format!("--object-format={format}"),
        ],
    )?;
    let absolute = |name: &str| {
        git::git(
            root,
            &["rev-parse", "--path-format=absolute", "--git-path", name],
        )
    };
    fs::write(store.join("objects/info/alternates"), absolute("objects")?).map_err(runtime)?;
    let exclude = String::from_utf8_lossy(&absolute("info/exclude")?)
        .trim()
        .to_owned();
    let excludes = format!("core.excludesFile={exclude}");
    let tree = format!("--work-tree={}", root.to_string_lossy());
    let run = |args: &[&str]| {
        let mut all = vec!["-c", "core.bare=false", "-c", &excludes, &tree];
        all.extend_from_slice(args);
        git::git(store, &all)
    };
    run(&["read-tree", &head])?;
    run(&["add", "-A", "--", "."])?;
    let changed = run(&[
        "diff",
        "--cached",
        "--name-only",
        "--no-renames",
        "-z",
        &head,
    ])?;
    let mut withheld = Vec::new();
    for raw in changed.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let name = std::ffi::OsStr::from_bytes(raw);
        let text = name.to_string_lossy().into_owned();
        let path = root.join(name);
        let mut secret = git::SENSITIVE.is_match(&text) && !git::GIT_METADATA.is_match(&text);
        if !secret && path.is_file() && !path.is_symlink() {
            secret = file_has_secret(&path)?;
        }
        if secret {
            run(&["reset", "-q", &head, "--", &text])?;
            withheld.push(text);
        }
    }
    let written = String::from_utf8_lossy(&run(&["write-tree"])?)
        .trim()
        .to_owned();
    let commit = run(&[
        "commit-tree",
        &written,
        "-p",
        &head,
        "-m",
        "AutoRouter snapshot of uncommitted work",
    ])?;
    let commit = String::from_utf8_lossy(&commit).trim().to_owned();
    git::git(store, &["update-ref", "refs/heads/snapshot", &commit])?;
    Ok(Map::from_iter([
        ("base".into(), json!(commit)),
        ("head".into(), json!(head)),
        ("source".into(), json!(store.to_string_lossy())),
        ("withheld".into(), json!(withheld)),
    ]))
}

/// Decides which revision a task sees for one repository.
pub fn pin(name: &str, path: &Path, mode: &str, store: &Path) -> Result<Map<String, Value>, Fail> {
    let dirty = uncommitted(path)?;
    let head = revision(path)?;
    let text = path.to_string_lossy();
    let mut record = Map::from_iter([
        ("path".to_owned(), json!(text)),
        ("base".into(), json!(head)),
        ("head".into(), json!(head)),
        ("source".into(), json!(text)),
        ("uncommitted".into(), json!(dirty.len())),
        ("dirty_mode".into(), json!("clean")),
    ]);
    if dirty.is_empty() {
        return Ok(record);
    }
    match mode {
        "snapshot" => record.extend(snapshot(path, store)?),
        "committed" => {}
        _ => {
            return Err(invalid(format!(
                "Repository {name} has {} uncommitted paths. Choose --dirty snapshot (include them in an isolated copy) or --dirty committed (work from HEAD only). Your files are not modified either way.",
                dirty.len()
            )));
        }
    }
    record.insert("dirty_mode".into(), mode.into());
    Ok(record)
}
