//! `autorouter knowledge`: the operator's view of saved knowledge, and saving one discovery.

use super::{protocol, record, workspace_dir};
use autorouter_core::{
    Result,
    memory::Memory,
    validity::{self, Checker},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

pub const STATES: [&str; 4] = [
    "verified",
    "historical",
    "revalidation-required",
    "superseded",
];
const CLASSES: [&str; 7] = [
    "finding",
    "bugfix",
    "decision",
    "architecture",
    "failure",
    "benchmark",
    "hypothesis",
];
const USAGE: &str = "Usage: autorouter knowledge record --class CLASS [--depends FILE]... \
    [--interface \"NAME VERSION\"]... \"what you found\" [-- CHECK COMMAND]";

fn granted(root: &Path) -> Option<PathBuf> {
    let profile = super::profile(root)?;
    (profile["root"].as_str() == root.to_str())
        .then(|| profile["vault"].as_str().map(PathBuf::from))
        .flatten()
        .filter(|v| v.is_dir() && v.canonicalize().is_ok_and(|real| real == *v))
}

fn frontmatter(text: &str) -> &str {
    text.strip_prefix("---\n")
        .and_then(|rest| rest.split("---\n").next())
        .unwrap_or("")
}

fn provenance(entry: &mut Value, front: &str) {
    let record = validity::parse(front);
    let line = |key: &str| {
        front
            .lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix(": "))
            .map(str::to_owned)
    };
    entry["project"] = json!(record.project);
    entry["git_revision"] = json!(record.revision);
    entry["created"] = json!(line("created"));
    entry["depends"] = json!(record.depends.iter().map(|d| &d.1).collect::<Vec<_>>());
    entry["tools"] = json!(record.tools.iter().map(|t| &t.1).collect::<Vec<_>>());
    entry["unchecked"] = json!(record.interfaces);
}

/// Task knowledge of the repository here, and the states of the architecture notes found beside
/// it. Records of other projects are not shown.
pub fn search(
    query: &str,
    wanted: Option<&str>,
    notes_root: &Path,
    found: &mut Value,
) -> Result<()> {
    let Ok(root) = super::repository() else {
        found["records"] = json!([]);
        found["records_note"] = "Run this inside a Git repository to see its task knowledge".into();
        return Ok(());
    };
    let keep = |state: &str| wanted.is_none_or(|w| w == state);
    let mut checker = Checker::new(&root);
    if let Some(notes) = found["obsidian"].as_array_mut() {
        notes.retain_mut(|note| {
            let path = note["path"].as_str().unwrap_or("");
            let text = fs::read_to_string(notes_root.join(path)).unwrap_or_default();
            let front = frontmatter(&text);
            let Some((state, reason)) = checker.assess(&validity::parse(front)) else {
                return false;
            };
            note["state"] = state.name().into();
            note["reason"] = reason.into();
            provenance(note, front);
            keep(state.name())
        });
    }
    let mut records = Vec::new();
    match granted(&root) {
        Some(vault) => {
            let identity = format!("{:x}", Sha256::digest(vault.as_os_str().as_bytes()));
            let database = workspace_dir(&root)?.join(format!("{identity}.sqlite"));
            let mut memory = Memory::open(&vault, &database)?;
            memory.ensure_current()?;
            let rows = validity::scoped_search(&memory, &root, query, 32, "")?;
            for (state, mut entry) in validity::judge(&memory, &root, rows)? {
                if !keep(state.name()) {
                    continue;
                }
                let path = entry["path"].as_str().unwrap_or("").to_owned();
                let text = memory.body(&path)?.unwrap_or_default();
                provenance(&mut entry, frontmatter(&text));
                records.push(entry);
            }
        }
        None => {
            found["records_note"] =
                "No notes folder is granted here: autorouter workspace --vault DIR".into();
        }
    }
    records.truncate(10);
    found["records"] = records.into();
    Ok(())
}

/// Saves one discovery. It is verified only when the check given with it passes here and now.
pub fn record(args: &[String]) -> Result<Value> {
    let (mut class, mut depends, mut interfaces, mut words) = ("", Vec::new(), Vec::new(), vec![]);
    let (args, check) = match args.iter().position(|a| a == "--") {
        Some(at) => (&args[..at], &args[at + 1..]),
        None => (args, &[][..]),
    };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--class" => class = rest.next().ok_or(USAGE)?,
            "--depends" => depends.push(rest.next().ok_or(USAGE)?.clone()),
            "--interface" => interfaces.push(rest.next().ok_or(USAGE)?.clone()),
            a if a.starts_with("--") => return Err(USAGE.into()),
            a => words.push(a),
        }
    }
    let text = words.join(" ");
    if !CLASSES.contains(&class) || text.trim().is_empty() {
        return Err(format!("{USAGE}\nCLASS is one of: {}", CLASSES.join(", ")).into());
    }
    let root = super::repository()?;
    let vault =
        granted(&root).ok_or("Grant a notes folder first: autorouter workspace --vault DIR")?;
    let command = check.join(" ");
    if protocol::secret(&text) || protocol::secret(&command) {
        return Err("The note or its check contains credential-like text".into());
    }
    if let Some((program, arguments)) = check.split_first() {
        // It runs as the caller, inside whatever sandbox the caller is already in.
        let status = Command::new(program)
            .args(arguments)
            .current_dir(&root)
            .stdout(std::io::stderr())
            .status()?;
        if !status.success() {
            return Err(format!("The check failed ({status}); nothing was saved").into());
        }
    }
    let head = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["rev-parse", "HEAD"])
        .output()?;
    if !head.status.success() {
        return Err("The repository has no commit yet".into());
    }
    let revision = String::from_utf8(head.stdout)?.trim().to_owned();
    let (name, content) = record::manual(
        &root,
        &revision,
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        &record::Manual {
            class,
            text: &text,
            depends: &depends,
            interfaces: &interfaces,
            checked: (!check.is_empty()).then_some(command.as_str()),
        },
    )?;
    let destination = vault.join(&name);
    let duplicate = destination.exists();
    if !duplicate {
        super::atomic(&destination, content.as_bytes()).map_err(|e| e.to_string())?;
    }
    let status = if content.contains("\nstatus: verified\n") {
        "verified"
    } else {
        "unverified"
    };
    Ok(json!({"note": name, "status": status, "duplicate": duplicate}))
}
