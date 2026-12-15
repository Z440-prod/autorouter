//! Whether a saved note still applies to a checkout. The evidence is file content, never the commit
//! graph, so merges, squashes and rebases do not matter. What cannot be shown unchanged is not
//! called verified. Note text is untrusted: it names files to compare and nothing else.

use crate::Result;
use crate::memory::Memory;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

/// Larger dependencies are not hashed, and a record lists no more than this many.
pub const MAX_FILE: u64 = 4_000_000;
pub const MAX_DEPENDS: usize = 64;
/// The recorded hash of a path that did not exist.
pub const ABSENT: &str = "absent";

/// Programs whose version can be recorded, with the arguments that print it. A note only ever
/// selects from this list.
const TOOLS: [(&str, &[&str]); 5] = [
    ("rustc", &["-V"]),
    ("node", &["--version"]),
    ("python3", &["--version"]),
    ("go", &["version"]),
    ("cc", &["--version"]),
];

/// Build settings that change behaviour and are not secrets. Only a hash of them is stored.
const SETTINGS: [&str; 11] = [
    "RUSTFLAGS",
    "CARGO_BUILD_TARGET",
    "NODE_ENV",
    "GOOS",
    "GOARCH",
    "GOFLAGS",
    "CC",
    "CXX",
    "CFLAGS",
    "CXXFLAGS",
    "LDFLAGS",
];

/// The programs whose version matters to these files.
pub fn tools_for<'a>(paths: impl IntoIterator<Item = &'a str>) -> Vec<&'static str> {
    let mut found = HashSet::new();
    for path in paths {
        let name = path.rsplit('/').next().unwrap_or(path);
        let tool = match (name, name.rsplit_once('.').map_or("", |n| n.1)) {
            ("Cargo.toml" | "Cargo.lock" | "rust-toolchain" | "rust-toolchain.toml", _)
            | (_, "rs") => "rustc",
            ("package.json" | "package-lock.json" | "pnpm-lock.yaml" | "yarn.lock", _)
            | (_, "js" | "mjs" | "cjs" | "ts" | "tsx") => "node",
            ("pyproject.toml" | "requirements.txt" | "uv.lock" | "poetry.lock", _) | (_, "py") => {
                "python3"
            }
            ("go.mod" | "go.sum", _) | (_, "go") => "go",
            ("Makefile" | "CMakeLists.txt", _) | (_, "c" | "cc" | "cpp" | "h" | "hpp") => "cc",
            _ => continue,
        };
        found.insert(tool);
    }
    TOOLS
        .iter()
        .map(|t| t.0)
        .filter(|t| found.contains(t))
        .collect()
}

/// A hash of what the program reports. It runs from `/`, so that nothing in a repository can
/// choose which program that is.
pub fn tool_version(name: &str) -> Option<String> {
    let (name, args) = TOOLS.iter().find(|t| t.0 == name)?;
    let output = Command::new("timeout")
        .arg("5")
        .arg(name)
        .args(*args)
        .current_dir("/")
        .env("RUSTUP_AUTO_INSTALL", "0")
        .env("GOTOOLCHAIN", "local")
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    Some(digest(&output.stdout))
}

pub fn settings_fingerprint() -> String {
    let set: Vec<u8> = SETTINGS
        .iter()
        .filter_map(|name| {
            let value = std::env::var_os(name)?;
            Some([name.as_bytes(), b"=", value.as_encoded_bytes(), b"\0"].concat())
        })
        .flatten()
        .collect();
    digest(&set)
}

/// Ordered by how far a reader may rely on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    Verified,
    Historical,
    Revalidation,
    Superseded,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Historical => "historical",
            Self::Revalidation => "revalidation-required",
            Self::Superseded => "superseded",
        }
    }
}

/// The provenance in a note's frontmatter. Absent fields stay absent.
#[derive(Debug, Default)]
pub struct Record {
    /// Set by `autorouter_record:`; other notes carry no dependency evidence.
    pub typed: bool,
    pub class: String,
    pub project: Option<String>,
    pub revision: Option<String>,
    pub verified: bool,
    pub depends: Vec<(String, String)>,
    /// The dependency list is known to be incomplete.
    pub partial: bool,
    pub supersedes: Vec<String>,
    pub superseded: bool,
    pub tools: Vec<(String, String)>,
    pub settings: Option<String>,
    /// Dependencies outside this machine's files, which nothing here can check.
    pub interfaces: Vec<String>,
}

pub fn parse(frontmatter: &str) -> Record {
    let mut record = Record::default();
    for line in frontmatter.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        // YAML allows a quoted key, and a comment after any whitespace.
        let key = key.trim_end().trim_matches(['"', '\'']);
        let value = match key {
            "project" | "git_revision" => value.split('#').next().unwrap_or(value),
            _ => value,
        };
        let value = value.trim().trim_matches(['"', '\'']);
        match key {
            "autorouter_record" => record.typed = true,
            "class" => value.clone_into(&mut record.class),
            "project" => record.project = Some(value.to_owned()),
            "git_revision"
                if (4..=64).contains(&value.len())
                    && value.bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                record.revision = Some(value.to_owned())
            }
            "status" => record.verified = value == "verified",
            "partial" => record.partial = value == "true",
            "supersedes" => record.supersedes.push(value.to_owned()),
            "superseded_by" => record.superseded = true,
            "tool" => match value.split_once(' ') {
                Some((hash, name)) => record.tools.push((hash.to_owned(), name.to_owned())),
                None => record.partial = true,
            },
            "env" => record.settings = Some(value.to_owned()),
            "interface" => record.interfaces.push(value.chars().take(80).collect()),
            "depends" => match value.split_once(' ') {
                Some((hash, path)) => record.depends.push((hash.to_owned(), path.to_owned())),
                None => record.partial = true,
            },
            _ => (),
        }
    }
    record
}

fn object_id(text: &str) -> bool {
    (40..=64).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Files that are never opened to hash, whatever a note says.
pub fn credential_like(path: &str) -> bool {
    path.split('/').any(|part| {
        let part = part.to_ascii_lowercase();
        part.starts_with(".env")
            || part.contains("credential")
            || part.contains("secret")
            || part.starts_with("id_rsa")
            || part.starts_with("id_ed25519")
            || part.ends_with(".pem")
            || part.ends_with(".key")
            || matches!(
                part.as_str(),
                "auth.json" | ".netrc" | ".npmrc" | ".pypirc" | ".git" | ".ssh"
            )
    })
}

fn relative(path: &str) -> bool {
    !path.is_empty()
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
        && !credential_like(path)
}

fn git(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    // A repository's own configuration must not get to run a monitor program here.
    let mut command = Command::new("git");
    // An inherited repository variable would override the checkout being judged.
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        command.env_remove(name);
    }
    let output = command
        .args(["-c", "core.fsmonitor=false", "-C"])
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

/// The same identifier for every clone and worktree of one history.
pub fn project_id(root: &Path) -> Option<String> {
    let roots = git(root, &["rev-list", "--max-parents=0", "HEAD"])?;
    let roots = String::from_utf8(roots).ok()?;
    roots.lines().min().map(str::to_owned)
}

/// The hash a record stores for a path as committed at `revision`. `None` means it cannot be a
/// dependency that is checked later.
pub fn committed(root: &Path, revision: &str, path: &str) -> Option<String> {
    if !relative(path) || !object_id(revision) {
        return None;
    }
    let spec = format!("{revision}:{path}");
    match git(root, &["cat-file", "-t", &spec]) {
        None => Some(ABSENT.into()),
        Some(kind) if kind == b"blob\n" => git(root, &["cat-file", "blob", &spec])
            .filter(|bytes| bytes.len() as u64 <= MAX_FILE)
            .map(|bytes| digest(&bytes)),
        Some(_) => None,
    }
}

/// The hash of a path as it is in the working tree now.
pub fn fingerprint(root: &Path, path: &str) -> Option<String> {
    Checker::new(root).current(path)
}

/// Judges records against one checkout, hashing each file at most once.
pub struct Checker {
    root: PathBuf,
    head: Option<String>,
    project: Option<String>,
    clean: Option<bool>,
    hashes: HashMap<String, Option<String>>,
}

impl Checker {
    pub fn new(root: &Path) -> Self {
        let head = git(root, &["rev-parse", "HEAD"])
            .and_then(|o| String::from_utf8(o).ok())
            .map(|o| o.trim().to_owned());
        Self {
            root: root.to_owned(),
            head,
            project: project_id(root),
            clean: None,
            hashes: HashMap::new(),
        }
    }

    fn foreign(&self, record: &Record) -> bool {
        record
            .project
            .as_deref()
            .is_some_and(|p| p != "global" && Some(p) != self.project.as_deref())
    }

    /// Scope applies even when dependency-aware presentation is disabled.
    pub fn in_scope(&self, record: &Record) -> bool {
        !self.foreign(record)
            && (record.typed && record.project.is_some()
                || record.revision.as_deref().is_none_or(|revision| {
                    git(
                        &self.root,
                        &["cat-file", "-e", &format!("{revision}^{{commit}}")],
                    )
                    .is_some()
                }))
    }

    fn version(&mut self, tool: &str) -> Option<String> {
        self.hashes
            .entry(format!("\0{tool}"))
            .or_insert_with(|| tool_version(tool))
            .clone()
    }

    /// The working-tree content of a dependency, committed or not.
    fn current(&mut self, path: &str) -> Option<String> {
        if let Some(known) = self.hashes.get(path) {
            return known.clone();
        }
        let found = relative(path)
            .then(|| self.root.join(path))
            .and_then(|file| match fs::symlink_metadata(&file) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(ABSENT.into()),
                Ok(meta) if meta.is_file() && meta.len() <= MAX_FILE => {
                    let real = file.canonicalize().ok()?;
                    let root = self.root.canonicalize().ok()?;
                    real.starts_with(root)
                        .then(|| fs::read(real).ok())
                        .flatten()
                        .map(|bytes| digest(&bytes))
                }
                _ => None,
            });
        self.hashes.insert(path.to_owned(), found.clone());
        found
    }

    /// Whether the checkout is exactly the recorded commit.
    fn unmoved(&mut self, record: &Record) -> bool {
        record.revision.is_some()
            && record.revision == self.head
            && *self.clean.get_or_insert_with(|| {
                git(
                    &self.root,
                    &["status", "--porcelain", "--untracked-files=normal"],
                )
                .is_some_and(|o| o.is_empty())
            })
    }

    /// `None` when the record belongs to another project.
    pub fn assess(&mut self, record: &Record) -> Option<(State, String)> {
        if !self.in_scope(record) {
            return None;
        }
        let at = record
            .revision
            .as_deref()
            .map_or("an unrecorded commit", |r| r.get(..12).unwrap_or(r));
        let state = |state, reason: &str| Some((state, reason.to_owned()));
        if record.superseded {
            return state(State::Superseded, "replaced by a newer record");
        }
        if !record.typed {
            if record.revision.is_none() {
                return state(State::Historical, "a note without recorded provenance");
            }
            return if self.unmoved(record) {
                state(
                    State::Historical,
                    "written for this commit; no dependencies recorded",
                )
            } else {
                state(
                    State::Revalidation,
                    &format!("written at {at}; no dependencies recorded"),
                )
            };
        }
        match record.class.as_str() {
            "preference" | "practice" => {
                return state(State::Verified, "does not depend on the code");
            }
            "hypothesis" => return state(State::Revalidation, "an untested hypothesis"),
            "benchmark" => return state(State::Historical, &format!("measured at {at}")),
            "decision" if record.depends.is_empty() => {
                return state(State::Historical, "a decision, in force until superseded");
            }
            _ => (),
        }
        if !record.verified {
            return state(State::Revalidation, "never verified");
        }
        for (hash, path) in &record.depends {
            match self.current(path) {
                Some(now) if now == *hash => (),
                Some(now) if now == ABSENT => {
                    return state(State::Revalidation, &format!("{path} is gone"));
                }
                Some(_) => return state(State::Revalidation, &format!("{path} changed")),
                None => return state(State::Revalidation, &format!("{path} cannot be checked")),
            }
        }
        for (hash, tool) in &record.tools {
            match self.version(tool) {
                Some(now) if now == *hash => (),
                Some(_) => {
                    return state(State::Revalidation, &format!("the {tool} version changed"));
                }
                None => return state(State::Revalidation, &format!("{tool} cannot be checked")),
            }
        }
        if record
            .settings
            .as_ref()
            .is_some_and(|recorded| *recorded != settings_fingerprint())
        {
            return state(State::Revalidation, "build environment settings differ");
        }
        if (record.depends.is_empty() || record.partial) && !self.unmoved(record) {
            return state(State::Revalidation, "its dependencies are not all known");
        }
        if !record.interfaces.is_empty() {
            let names = record.interfaces.join(", ");
            state(
                State::Historical,
                &format!("external dependency not checked: {names}"),
            )
        } else if record.class == "failure" {
            state(
                State::Historical,
                &format!("an approach that failed at {at}"),
            )
        } else {
            state(
                State::Verified,
                "recorded files and versions are unchanged; behaviour was not re-run",
            )
        }
    }

    /// The names that trustworthy records of this project replace.
    pub fn replaced<'a>(&self, frontmatters: impl IntoIterator<Item = &'a str>) -> HashSet<String> {
        frontmatters
            .into_iter()
            .map(parse)
            .filter(|r| r.class != "hypothesis" && (r.verified || !r.typed) && self.in_scope(r))
            .flat_map(|r| r.supersedes)
            .collect()
    }
}

/// Longest text one record contributes to a prompt.
const EXCERPT: usize = 400;

fn frontmatter(metadata: &str) -> String {
    serde_json::from_str::<Value>(metadata)
        .ok()
        .and_then(|m| m["frontmatter"].as_str().map(str::to_owned))
        .unwrap_or_default()
}

pub fn scoped_rows(memory: &Memory, root: &Path, rows: Vec<Value>) -> Result<Vec<Value>> {
    if rows.is_empty() {
        return Ok(rows);
    }
    let checker = Checker::new(root);
    let mut scoped = Vec::new();
    for row in rows {
        let path = row["path"].as_str().unwrap_or("");
        if let Some((_, metadata)) = memory.note(path)?
            && checker.in_scope(&parse(&frontmatter(&metadata)))
        {
            scoped.push(row);
        }
    }
    Ok(scoped)
}

/// Ranked rows examined, so that other projects' notes cannot crowd out this one's.
const CANDIDATES: usize = 5000;

/// The best `limit` notes this checkout may see.
pub fn scoped_search(
    memory: &Memory,
    root: &Path,
    query: &str,
    limit: usize,
    folder: &str,
) -> Result<Vec<Value>> {
    let checker = Checker::new(root);
    let mut scoped = Vec::new();
    for row in memory.search(query, CANDIDATES, folder)? {
        if scoped.len() == limit {
            break;
        }
        let path = row["path"].as_str().unwrap_or("");
        if let Some((_, metadata)) = memory.note(path)?
            && checker.in_scope(&parse(&frontmatter(&metadata)))
        {
            scoped.push(row);
        }
    }
    Ok(scoped)
}

/// Search rows with their state, the most reliable first and relevance order within a state.
/// Other projects' records are dropped; superseded ones are kept and marked.
pub fn judge(memory: &Memory, root: &Path, rows: Vec<Value>) -> Result<Vec<(State, Value)>> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let mut checker = Checker::new(root);
    let superseding: Vec<String> = memory
        .superseding()?
        .iter()
        .map(|m| frontmatter(m))
        .collect();
    let replaced = checker.replaced(superseding.iter().map(String::as_str));
    let mut judged = Vec::new();
    for row in rows {
        let path = row["path"].as_str().unwrap_or("").to_owned();
        let Some((hash, metadata)) = memory.note(&path)? else {
            continue;
        };
        let mut record = parse(&frontmatter(&metadata));
        let name = path.rsplit('/').next().unwrap_or(&path);
        record.superseded |=
            replaced.contains(name) || replaced.contains(name.strip_suffix(".md").unwrap_or(name));
        let Some((state, reason)) = checker.assess(&record) else {
            continue;
        };
        // A record is written to be read whole; an ordinary note keeps its matching snippet.
        let text = if record.typed {
            let body = memory.body(&path)?.unwrap_or_default();
            body.splitn(3, "---\n")
                .last()
                .unwrap_or("")
                .trim()
                .to_owned()
        } else {
            row["excerpt"].as_str().unwrap_or("").to_owned()
        };
        let text: String = text.chars().take(EXCERPT).collect();
        let class = (!record.class.is_empty()).then_some(record.class);
        judged.push((
            state,
            json!({"path": path, "sha256": hash, "git_revision": record.revision, "class": class,
                   "state": state.name(), "reason": reason, "excerpt": text}),
        ));
    }
    judged.sort_by_key(|(state, _)| *state);
    Ok(judged)
}

/// What a prompt receives: at most three, never superseded, at most two that are not verified.
pub fn select(judged: Vec<(State, Value)>) -> Vec<Value> {
    let mut doubtful = 0;
    judged
        .into_iter()
        .filter(|(state, _)| match state {
            State::Verified => true,
            State::Superseded => false,
            _ => {
                doubtful += 1;
                doubtful <= 2
            }
        })
        .take(3)
        .map(|(_, note)| note)
        .collect()
}
