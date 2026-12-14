//! Repository access mediated by AutoRouter, ported from `fusion_agent.py` and `integrity.py`.
//!
//! The provider never gets a shell or filesystem. It calls these tools and they answer from
//! committed Git content plus a candidate overlay. Commands run in the sandbox on a throwaway copy.
//! Only the write tools change the candidate; nothing here touches a working tree or a ref.

use super::{
    Fail, atomic,
    git::{self, GIT_METADATA, MATERIAL, Project, SENSITIVE, check_path, protected, safe},
    protocol::{encode, secret},
    sha256,
    stdlib::SHADOWABLE,
    toolchain::{self, Toolchain},
};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    sync::LazyLock,
};

pub const MAIN: &str = "main";
const MAX_SOURCE: usize = 400_000;
pub const MAX_OUTPUT: usize = 8_000;
const MAX_TREE: usize = 200_000_000;
const SMALL_REPO: usize = 12_000;
const MAX_INDEXED: usize = 20_000;

macro_rules! pattern {
    ($name:ident, $text:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($text).expect("valid pattern"));
    };
}
pattern!(NOTICE, r"\[PARTIAL(?: line)?: \d+ of \d+ ");
pattern!(
    IMPORTANT,
    r"(?i)\b(?:error|fail(?:ed|ure)?|exception|traceback|panic|assert\w*|warning|critical|vulnerab\w*|severity|denied|CWE-\d+)\b|error\[E\d+\]"
);
pattern!(
    CONFIGURATION,
    r"(?i)(?:^|/)(?:conftest\.py|pytest\.ini|tox\.ini|justfile|(?:gnu)?makefile|package(?:-lock)?\.json|pyproject\.toml|cargo\.toml|go\.mod|__init__\.py)$"
);
pattern!(DURATION, r"\d+(\.\d+)?s\b");
pattern!(
    SYMBOL,
    r"(?m)^\s*(?:pub(?:\([a-z]+\))?\s+)?(?:async\s+)?(?:def|class|fn|struct|enum|trait|impl|function|interface|type|mod|func)\s+([A-Za-z_][A-Za-z0-9_]*)"
);

/// Python's `str.splitlines`, which the line numbers shown to a model depend on.
pub fn lines(text: &str) -> Vec<&str> {
    let breaks = |c: char| {
        matches!(
            c,
            '\n' | '\r'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        )
    };
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(breaks) {
        out.push(&rest[..at]);
        let mut width = rest[at..].chars().next().map_or(1, char::len_utf8);
        if rest[at..].starts_with("\r\n") {
            width = 2;
        }
        rest = &rest[at + width..];
    }
    if !rest.is_empty() {
        out.push(rest);
    }
    out
}

fn head(text: &str, chars: usize) -> &str {
    text.char_indices()
        .nth(chars)
        .map_or(text, |(at, _)| &text[..at])
}

fn count(text: &str) -> usize {
    text.chars().count()
}

pub fn redact(text: &str) -> String {
    if !secret(text) {
        return text.to_owned();
    }
    let cleaned = lines(text)
        .into_iter()
        .map(|line| {
            if secret(line) {
                "[line withheld: credential-like content]"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    if secret(&cleaned) {
        return "[output withheld: credential-like content]".into();
    }
    cleaned
}

/// Stores the full text under its own hash, owner-only.
fn keep(directory: &Path, text: &str) -> Result<String, Fail> {
    let io = |e: std::io::Error| Fail::Runtime(e.to_string());
    let name = sha256(text.as_bytes());
    let folder = directory.join("artifacts");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&folder)
        .map_err(io)?;
    let path = folder.join(format!("{name}.txt"));
    if fs::read(&path).ok().as_deref() != Some(text.as_bytes()) {
        let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)
            .and_then(|mut f| f.write_all(text.as_bytes()))
            .map_err(io)?;
        fs::rename(&temporary, &path).map_err(io)?;
    }
    Ok(name)
}

pub(super) fn load_artifact_text(directory: &Path, artifact: &str) -> Result<String, Fail> {
    let unknown = || Fail::Invalid("Unknown artifact ID".into());
    static ID: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("^[0-9a-f]{64}$").expect("valid pattern"));
    if !ID.is_match(artifact) {
        return Err(unknown());
    }
    let path = directory.join("artifacts").join(format!("{artifact}.txt"));
    if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
        return Err(unknown());
    }
    let text = String::from_utf8(fs::read(&path).map_err(|_| unknown())?).map_err(|_| unknown())?;
    if sha256(text.as_bytes()) != artifact {
        return Err(Fail::Invalid(
            "Artifact content no longer matches its hash".into(),
        ));
    }
    Ok(text)
}

/// The text itself when it fits; otherwise head, diagnostic lines, tail and an explicit notice.
fn excerpt(text: &str, limit: usize, directory: Option<&Path>) -> Result<String, Fail> {
    const KEPT: usize = 2_000;
    let total = count(text);
    if total <= limit {
        return Ok(text.to_owned());
    }
    let half = if limit > 2 * KEPT {
        ((limit - KEPT) / 2).max(1)
    } else {
        limit / 2
    };
    let characters: Vec<char> = text.chars().collect();
    let part = |range: &[char]| range.iter().collect::<String>();
    let middle = part(&characters[half..total - half]);
    let mut room = if limit > 2 * KEPT { KEPT } else { 0 };
    let matches: Vec<&str> = lines(&middle)
        .into_iter()
        .filter(|l| IMPORTANT.is_match(l))
        .collect();
    let mut rescued = Vec::new();
    for line in &matches {
        if count(line) + 1 > room {
            break;
        }
        room -= count(line) + 1;
        rescued.push(*line);
    }
    let mut note = format!(
        "[PARTIAL: {} of {total} characters omitted here; original {} bytes, sha256 {}.",
        count(&middle),
        text.len(),
        sha256(text.as_bytes())
    );
    match directory {
        Some(directory) => note.push_str(&format!(
            " Full text: read_output(id=\"{}\", offset=0).",
            keep(directory, text)?
        )),
        None => note.push_str(" No artifact was stored; narrow the request to see the rest."),
    }
    if !matches.is_empty() {
        note.push_str(&format!(
            " {} of {} diagnostic lines from the omitted part follow.",
            rescued.len(),
            matches.len()
        ));
    }
    let rescued: String = rescued.iter().map(|l| format!("{l}\n")).collect();
    Ok(format!(
        "{}\n{note}]\n{rescued}{}",
        part(&characters[..half]),
        part(&characters[total - half..])
    ))
}

/// Redacts, then shortens only with an explicit notice.
pub fn clip(text: &str, limit: usize, directory: Option<&Path>) -> Result<String, Fail> {
    excerpt(&redact(text), limit, directory)
}

/// A list shortened for a handoff, with the omission stated as its last entry.
pub fn bounded(
    items: &[String],
    limit: usize,
    chars: usize,
    directory: &Path,
) -> Result<Vec<String>, Fail> {
    let mut out = items
        .iter()
        .take(limit)
        .map(|item| excerpt(&redact(item), chars, Some(directory)))
        .collect::<Result<Vec<_>, _>>()?;
    if items.len() > limit {
        let rest: Vec<String> = items.iter().map(|i| redact(i)).collect();
        out.push(format!(
            "[PARTIAL: {} of {} items omitted. Full list: read_output(id=\"{}\").]",
            items.len() - limit,
            items.len(),
            keep(directory, &rest.join("\n"))?
        ));
    }
    Ok(out)
}

/// The tool catalogue exactly as the Python orchestrator sends it to the provider.
pub fn specs() -> Value {
    let text = json!({"type": "string"});
    let list = json!({"type": "array", "items": text});
    let int = json!({"type": "integer"});
    let repo = json!({"type": "string", "description": "Authorized repository name; default main"});
    let tool = |name: &str, description: &str, properties: &[(&str, &Value)], required: &[&str]| {
        let properties: Map<String, Value> = properties
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).clone()))
            .collect();
        json!({"type": "function", "name": name, "description": description, "inputSchema": {
            "type": "object", "properties": properties, "required": required,
            "additionalProperties": false}})
    };
    json!([
        tool(
            "list_files",
            "List committed and candidate files under an optional directory prefix.",
            &[("repo", &repo), ("prefix", &text)],
            &[]
        ),
        tool(
            "search",
            "Case-insensitive literal text search. Separate alternatives with '|'. Returns path:line: text.",
            &[("repo", &repo), ("query", &text), ("prefix", &text)],
            &["query"]
        ),
        tool(
            "read_file",
            "Read a file, optionally from line `start` for `lines` lines.",
            &[
                ("repo", &repo),
                ("path", &text),
                ("start", &int),
                ("lines", &int)
            ],
            &["path"]
        ),
        tool(
            "find_symbol",
            "Locate definitions by name, with the files that import their modules. Cheaper than reading.",
            &[("repo", &repo), ("name", &text)],
            &["name"]
        ),
        tool(
            "git_history",
            "Recent commits (optionally for one path), or one commit's message and diff.",
            &[("repo", &repo), ("path", &text), ("commit", &text)],
            &[]
        ),
        tool(
            "run_command",
            "Run a system command (argv, no shell) in an isolated, offline copy of the candidate. \
              The primary repository is the working directory /repo; others are /repos/NAME. Files the command \
              writes are discarded.",
            &[("repo", &repo), ("argv", &list), ("timeout", &int)],
            &["argv"]
        ),
        tool(
            "read_output",
            "Read the full text behind a [PARTIAL] notice, by its artifact id, from character `offset`.",
            &[("id", &text), ("offset", &int)],
            &["id"]
        ),
        tool(
            "write_file",
            "Create or replace a whole file in the candidate.",
            &[("repo", &repo), ("path", &text), ("content", &text)],
            &["path", "content"]
        ),
        tool(
            "replace_in_file",
            "Replace one exact, unique occurrence of `old` with `new` in the candidate.",
            &[
                ("repo", &repo),
                ("path", &text),
                ("old", &text),
                ("new", &text)
            ],
            &["path", "old", "new"]
        ),
        tool(
            "delete_file",
            "Delete a file from the candidate.",
            &[("repo", &repo), ("path", &text)],
            &["path"]
        ),
    ])
}

/// Parameters in declaration order and how many of them are required.
const SIGNATURES: [(&str, &[&str], usize); 10] = [
    ("list_files", &["repo", "prefix"], 0),
    ("search", &["query", "repo", "prefix"], 1),
    ("find_symbol", &["name", "repo"], 1),
    ("read_file", &["path", "repo", "start", "lines"], 1),
    ("read_output", &["id", "offset"], 1),
    ("git_history", &["repo", "path", "commit"], 0),
    ("run_command", &["argv", "repo", "timeout"], 1),
    ("write_file", &["path", "content", "repo"], 2),
    ("replace_in_file", &["path", "old", "new", "repo"], 3),
    ("delete_file", &["path", "repo"], 1),
];

fn check_arguments(name: &str, args: &Map<String, Value>) -> Result<(), Fail> {
    let (_, parameters, required) = SIGNATURES
        .iter()
        .find(|s| s.0 == name)
        .ok_or_else(|| Fail::Invalid("Unknown tool".into()))?;
    let prefix = format!("Workbench.t_{name}()");
    if let Some(unknown) = args.keys().find(|k| !parameters.contains(&k.as_str())) {
        return Err(Fail::Invalid(format!(
            "{prefix} got an unexpected keyword argument '{unknown}'"
        )));
    }
    let missing: Vec<String> = parameters[..*required]
        .iter()
        .filter(|p| !args.contains_key(**p))
        .map(|p| format!("'{p}'"))
        .collect();
    if let Some((last, rest)) = missing.split_last() {
        let names = match rest {
            [] => last.clone(),
            [one] => format!("{one} and {last}"),
            many => format!("{}, and {last}", many.join(", ")),
        };
        let plural = if missing.len() == 1 { "" } else { "s" };
        return Err(Fail::Invalid(format!(
            "{prefix} missing {} required positional argument{plural}: {names}",
            missing.len()
        )));
    }
    // Stricter than Python: a mistyped argument is refused instead of coerced.
    for (key, value) in args {
        let valid = match key.as_str() {
            "start" | "lines" | "offset" | "timeout" => value.is_i64() || value.is_u64(),
            "argv" => true,
            _ => value.is_string(),
        };
        if !valid {
            return Err(Fail::Invalid(format!("`{key}` has the wrong type")));
        }
    }
    Ok(())
}

/// Python's `repr` of a string, which receipt labels for a command use.
fn quoted(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() && (c as u32) < 256 => {
                out.push_str(&format!("\\x{:02x}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// How Python prints an argument in a receipt label.
fn label(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => {
            let items: Vec<String> = items
                .iter()
                .map(|i| i.as_str().map_or_else(|| i.to_string(), quoted))
                .collect();
            format!("[{}]", items.join(", "))
        }
        other => other.to_string(),
    }
}

fn truthy(value: &&Value) -> bool {
    match value {
        Value::Null => false,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
    }
}

struct Indexed {
    symbols: Vec<String>,
    imports: Vec<String>,
}

pub(super) fn imports(path: &str, text: &str) -> Vec<String> {
    pattern!(
        PYTHON,
        r"(?m)^\s*(?:from\s+([.\w]+)\s+import\s+([\w, *]+)|import\s+([\w., ]+))"
    );
    pattern!(MODULE, r"(?m)^\s*(?:pub\s+)?mod\s+(\w+)\s*;");
    pattern!(USE, r"use\s+(?:crate|super|self)::([\w:]+)");
    pattern!(SCRIPT, r#"(?:from|require\()\s*['"](\.[^'"]+)['"]"#);
    let mut found = BTreeSet::new();
    match Path::new(path).extension().and_then(|e| e.to_str()) {
        Some("py") => {
            for m in PYTHON.captures_iter(text) {
                if let Some(module) = m.get(1) {
                    let module = module.as_str().trim_start_matches('.');
                    found.insert(module.to_owned());
                    for name in m[2].split(',') {
                        found.insert(
                            format!("{module}.{}", name.trim())
                                .trim_matches('.')
                                .to_owned(),
                        );
                    }
                } else {
                    for name in m[3].split(',') {
                        found.insert(name.trim().split(" as ").next().unwrap_or("").to_owned());
                    }
                }
            }
        }
        Some("rs") => {
            found.extend(MODULE.captures_iter(text).map(|m| m[1].to_owned()));
            found.extend(
                USE.captures_iter(text)
                    .map(|m| m[1].split("::").next().unwrap_or("").to_owned()),
            );
        }
        Some("js" | "ts" | "tsx" | "jsx") => {
            found.extend(SCRIPT.captures_iter(text).map(|m| m[1].to_owned()));
        }
        _ => {}
    }
    found.into_iter().filter(|x| !x.is_empty()).collect()
}

/// The result of one sandboxed command and everything it printed.
pub struct Ran {
    pub receipt: Value,
    pub output: Vec<u8>,
}

pub struct Workbench {
    /// Main first, then the operator's additional repositories in the order they were given.
    pub repos: Vec<(String, Project)>,
    directory: PathBuf,
    state_root: PathBuf,
    specifications: Map<String, Value>,
    origins: BTreeMap<String, String>,
    persist: bool,
    seen: HashMap<String, u64>,
    pub withheld: BTreeSet<String>,
    writable: Vec<String>,
    rules: Vec<String>,
    pub max_calls: u64,
    calls: u64,
    pub read_only: bool,
    pub max_files: usize,
    repeats: HashMap<String, u32>,
    pub output_limit: usize,
    /// repository -> path -> text, or null for a deletion
    pub overlay: Map<String, Value>,
    /// Name, success for every call made through `call`.
    pub log: Vec<(String, bool)>,
    /// Files of the main repository the model read, for the dependencies of a saved note.
    pub reads: std::collections::BTreeSet<String>,
}

pub struct Options {
    pub writable: Vec<String>,
    pub rules: Vec<String>,
    pub toolchains: Map<String, Value>,
    pub origins: BTreeMap<String, String>,
    pub persist: bool,
}

impl Workbench {
    pub fn new(
        repos: Vec<(String, Project)>,
        directory: &Path,
        state_root: &Path,
        options: Options,
    ) -> Result<Self, Fail> {
        let mut overlay: Map<String, Value> =
            repos.iter().map(|r| (r.0.clone(), json!({}))).collect();
        let store = directory.join("agent-overlay.json");
        if options.persist && store.is_file() {
            let saved: Value = fs::read(&store)
                .ok()
                .and_then(|raw| serde_json::from_slice(&raw).ok())
                .ok_or_else(|| Fail::Invalid("The saved candidate is unreadable".into()))?;
            for (name, files) in saved.as_object().into_iter().flatten() {
                if overlay.contains_key(name) {
                    overlay.insert(name.clone(), files.clone());
                }
            }
        }
        Ok(Self {
            repos,
            directory: directory.to_owned(),
            state_root: state_root.to_owned(),
            specifications: options.toolchains,
            origins: options.origins,
            persist: options.persist,
            seen: HashMap::new(),
            withheld: BTreeSet::new(),
            writable: options.writable,
            rules: options.rules,
            max_calls: 150,
            calls: 0,
            read_only: false,
            max_files: 60,
            repeats: HashMap::new(),
            output_limit: MAX_OUTPUT,
            overlay,
            log: Vec::new(),
            reads: Default::default(),
        })
    }

    fn names(&self) -> String {
        self.repos
            .iter()
            .map(|r| r.0.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub fn project(&self, name: &str) -> Result<&Project, Fail> {
        self.repos
            .iter()
            .find(|r| r.0 == name)
            .map(|r| &r.1)
            .ok_or_else(|| {
                Fail::Invalid(format!(
                    "Repository '{name}' is not authorized. Authorized: {}. Report it as a blocker \
                     if the objective needs it.",
                    self.names()
                ))
            })
    }

    fn candidate(&self, repo: &str, path: &str) -> Option<&Value> {
        self.overlay.get(repo)?.get(path)
    }

    pub fn paths(&self, name: &str, prefix: &str) -> Result<Vec<String>, Fail> {
        let project = self.project(name)?;
        let mut names: BTreeSet<&str> = project
            .entries
            .iter()
            .filter(|(_, e)| e.0 == "100644" || e.0 == "100755")
            .map(|(p, _)| p.as_str())
            .collect();
        for (path, text) in self.overlay[name].as_object().into_iter().flatten() {
            if text.is_null() {
                names.remove(path.as_str());
            } else {
                names.insert(path);
            }
        }
        let prefix = prefix.trim_matches('/');
        let below = format!("{prefix}/");
        Ok(names
            .into_iter()
            .filter(|p| safe(p) && (prefix.is_empty() || *p == prefix || p.starts_with(&below)))
            .map(str::to_owned)
            .collect())
    }

    pub fn text(&self, name: &str, path: &str) -> Result<String, Fail> {
        let project = self.project(name)?;
        check_path(path)?;
        let value = match (self.candidate(name, path), project.entries.get(path)) {
            (Some(value), _) => value.as_str().map(str::to_owned),
            (None, Some((mode, _, oid))) if mode == "100644" || mode == "100755" => {
                let raw = git::git(&project.root, &["cat-file", "blob", oid])?;
                if raw.len() > MAX_SOURCE || raw.contains(&0) {
                    return Err(Fail::Invalid(format!(
                        "{path} is binary or larger than {MAX_SOURCE} bytes"
                    )));
                }
                let value = String::from_utf8(raw)
                    .map_err(|_| Fail::Invalid(format!("{path} is not UTF-8 text")))?;
                if secret(&value) {
                    return Err(Fail::Invalid(format!(
                        "{path} contains credential-like content and is withheld"
                    )));
                }
                Some(value)
            }
            _ => None,
        };
        value.ok_or_else(|| Fail::Invalid(format!("{path} does not exist in {name}")))
    }

    /// Writes every repository's candidate beneath `destination/NAME`, without credentials.
    fn materialize(&mut self, destination: &Path, repository: bool) -> Result<(), Fail> {
        let io = |e: std::io::Error| Fail::Runtime(e.to_string());
        let mut total = 0;
        for (name, project) in &self.repos {
            let root = destination.join(name);
            fs::create_dir_all(&root).map_err(io)?;
            let overlay = &self.overlay[name];
            let (mut names, mut links) = (BTreeSet::new(), BTreeSet::new());
            for (path, (mode, kind, _)) in &project.entries {
                if kind == "blob" && (!SENSITIVE.is_match(path) || GIT_METADATA.is_match(path)) {
                    if mode == "120000" {
                        links.insert(path.as_str());
                    } else {
                        names.insert(path.as_str());
                    }
                }
            }
            for (path, text) in overlay.as_object().into_iter().flatten() {
                links.remove(path.as_str());
                if text.is_null() {
                    names.remove(path.as_str());
                } else {
                    names.insert(path);
                }
            }
            let committed: Vec<&str> = names
                .union(&links)
                .copied()
                .filter(|p| overlay.get(*p).is_none())
                .collect();
            let contents = project.blobs(&committed)?;
            let content = |path: &str| -> Vec<u8> {
                match overlay.get(path).and_then(Value::as_str) {
                    Some(text) => text.as_bytes().to_vec(),
                    None => contents.get(path).cloned().unwrap_or_default(),
                }
            };
            for path in &names {
                let raw = content(path);
                // Command output returns to the provider, so committed credentials stay out.
                if MATERIAL.is_match(&String::from_utf8_lossy(&raw)) {
                    self.withheld.insert(format!("{name}/{path}"));
                    continue;
                }
                total += raw.len();
                if total > MAX_TREE {
                    return Err(Fail::Invalid(
                        "Repository is too large for an isolated command copy".into(),
                    ));
                }
                let target = root.join(path);
                fs::create_dir_all(target.parent().unwrap_or(&root)).map_err(io)?;
                fs::write(&target, raw).map_err(io)?;
                if project.entries.get(*path).is_some_and(|e| e.0 == "100755") {
                    fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).map_err(io)?;
                }
            }
            for path in &links {
                // A symlink is recreated only when it stays inside the copy.
                let target = String::from_utf8_lossy(&content(path)).into_owned();
                let inside = Path::new(path)
                    .parent()
                    .unwrap_or(Path::new(""))
                    .join(&target);
                let mut depth = 0i64;
                let escapes = target.starts_with('/')
                    || inside.components().any(|c| {
                        match c {
                            Component::ParentDir => depth -= 1,
                            Component::Normal(_) => depth += 1,
                            _ => {}
                        }
                        depth < 0
                    });
                if !escapes {
                    let link = root.join(path);
                    fs::create_dir_all(link.parent().unwrap_or(&root)).map_err(io)?;
                    std::os::unix::fs::symlink(&target, link).map_err(io)?;
                }
            }
            if repository {
                // Many suites ask Git about their own tree; give them a one-commit repository.
                git::git(&root, &["init", "-q", "--template="])?;
                git::git(&root, &["add", "-A", "-f"])?;
                git::git(&root, &["commit", "-qm", "candidate", "--allow-empty"])?;
            }
        }
        Ok(())
    }

    fn specifications_for(&self, repo: &str) -> Vec<String> {
        let listed = |key: &str| {
            self.specifications
                .get(key)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|s| s.as_str().map(str::to_owned))
                        .collect::<Vec<_>>()
                })
                .filter(|a| !a.is_empty())
        };
        listed(repo).or_else(|| listed(MAIN)).unwrap_or_default()
    }

    pub fn toolchain(&self, repo: &str) -> Result<Option<Toolchain>, Fail> {
        let specs = self.specifications_for(repo);
        if specs.is_empty() {
            return Ok(None);
        }
        let mut result = toolchain::resolve(&specs, &self.state_root)?;
        // An editable install points at the operator's checkout, which is not mounted.
        let mut imports = Vec::new();
        for source in &result.sources {
            for (name, origin) in &self.origins {
                if let Ok(relative) = Path::new(source).strip_prefix(origin) {
                    let base = if name == MAIN {
                        "/repo".to_owned()
                    } else {
                        format!("/repos/{name}")
                    };
                    let relative = relative.to_string_lossy();
                    imports.push(if relative.is_empty() {
                        base
                    } else {
                        format!("{base}/{relative}")
                    });
                }
            }
        }
        if !imports.is_empty() {
            result.set("PYTHONPATH", imports.join(":"));
        }
        Ok(Some(result))
    }

    /// Runs one command on a fresh writable copy of the candidate and throws the copy away.
    /// With `guard`, altering an acceptance file of that copy fails the command.
    pub fn run(
        &mut self,
        argv: &[String],
        timeout: f64,
        log: &Path,
        repo: &str,
        guard: bool,
    ) -> Result<Ran, Fail> {
        let io = |e: std::io::Error| Fail::Runtime(e.to_string());
        self.project(repo)?;
        let toolchain = self.toolchain(repo)?;
        let temporary = tempfile::Builder::new()
            .prefix("autorouter-agent-")
            .tempdir()
            .map_err(io)?;
        let (tree, build) = (
            temporary.path().join("tree"),
            temporary.path().join("build"),
        );
        fs::create_dir(&build).map_err(io)?;
        self.materialize(&tree, toolchain.is_some())?;
        let mut watched = Vec::new();
        if guard {
            for (name, project) in &self.repos {
                let rules: &[String] = if name == MAIN { &self.rules } else { &[] };
                for path in project.entries.keys().filter(|p| protected(p, rules)) {
                    let file = tree.join(name).join(path);
                    if fs::symlink_metadata(&file).is_ok_and(|m| m.is_file()) {
                        let raw = fs::read(&file).map_err(io)?;
                        watched.push((file, raw));
                    }
                }
            }
        }
        let mounts: Vec<(PathBuf, String)> = self
            .repos
            .iter()
            .filter(|r| r.0 != MAIN)
            .map(|r| (tree.join(&r.0), format!("/repos/{}", r.0)))
            .collect();
        let mut receipt = git::verify(
            argv,
            &tree.join(repo),
            log,
            timeout,
            &git::Sandbox {
                writable: true,
                mounts: &mounts,
                toolchain: toolchain.as_ref(),
                build: Some(&build),
            },
        )?;
        let altered: Vec<String> = watched
            .iter()
            .filter(|(file, raw)| {
                !fs::symlink_metadata(file).is_ok_and(|m| m.is_file())
                    || fs::read(file).ok().as_ref() != Some(raw)
            })
            .filter_map(|(file, _)| file.strip_prefix(&tree).ok())
            .map(|p| p.to_string_lossy().into_owned())
            .take(5)
            .collect();
        if !altered.is_empty() {
            let note = format!(
                "\nAutoRouter: the command altered acceptance files: {}\n",
                altered.join(", ")
            );
            fs::OpenOptions::new()
                .append(true)
                .open(log)
                .and_then(|mut f| f.write_all(note.as_bytes()))
                .map_err(io)?;
            receipt["passed"] = false.into();
            if receipt["exit_code"] == 0 {
                receipt["exit_code"] = 125.into();
            }
        }
        Ok(Ran {
            receipt,
            output: fs::read(log).map_err(io)?,
        })
    }

    /// A small map so exploration starts somewhere: no file contents.
    pub fn orientation(&self) -> Result<Value, Fail> {
        let mut result = Map::new();
        for (name, project) in &self.repos {
            let names = self.paths(name, "")?;
            let mut folders: Vec<(String, u64)> = Vec::new();
            for path in &names {
                let key = path
                    .rsplit_once('/')
                    .map_or_else(|| "./".to_owned(), |(d, _)| format!("{d}/"));
                match folders.iter_mut().find(|f| f.0 == key) {
                    Some(folder) => folder.1 += 1,
                    None => folders.push((key, 1)),
                }
            }
            folders.sort_by_key(|f| std::cmp::Reverse(f.1));
            let directories: Map<String, Value> = folders
                .into_iter()
                .take(40)
                .map(|(k, v)| (k, v.into()))
                .collect();
            let mut documents: Vec<&String> = names
                .iter()
                .filter(|p| {
                    let lower = p.to_lowercase();
                    [".md", ".rst", ".txt"].iter().any(|s| lower.ends_with(s))
                })
                .collect();
            documents.sort_by_key(|p| (p.matches('/').count(), p.to_string()));
            documents.truncate(40);
            let commits = git::git(
                &project.root,
                &["log", "-8", "--format=%h %s", &project.revision],
            )?;
            result.insert(
                name.clone(),
                json!({
                    "toolchain": self.toolchain(name)?.unwrap_or_default().labels,
                    "tracked_files": names.len(),
                    "directories": directories,
                    "documents": documents,
                    "recent_commits": clip(&String::from_utf8_lossy(&commits), 1200, None)?,
                }),
            );
        }
        Ok(result.into())
    }

    /// Every authorized file when together they are tiny, else nothing: all or none, so the model
    /// can truthfully be told it has the complete tracked content.
    pub fn small_sources(&self) -> Result<Option<Value>, Fail> {
        let (mut out, mut total) = (Map::new(), 0);
        for (name, project) in &self.repos {
            let names = self.paths(name, "")?;
            let tracked = project
                .entries
                .values()
                .filter(|e| ["100644", "100755", "120000"].contains(&e.0.as_str()))
                .count();
            if names.len() > 40 || names.len() < tracked {
                return Ok(None);
            }
            let mut files = Map::new();
            for path in names {
                let Ok(text) = self.text(name, &path) else {
                    return Ok(None);
                };
                total += count(&text) + count(&path);
                if total > SMALL_REPO {
                    return Ok(None);
                }
                files.insert(path, text.into());
            }
            out.insert(name.clone(), files.into());
        }
        Ok((!out.is_empty()).then(|| out.into()))
    }

    fn list_files(&self, repo: &str, prefix: &str) -> Result<String, Fail> {
        let names = self.paths(repo, prefix)?;
        let mut text = names
            .iter()
            .take(600)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        if names.len() > 600 {
            text.push_str(&format!(
                "\n[{} more; narrow the prefix]",
                names.len() - 600
            ));
        }
        Ok(text)
    }

    fn search(&self, query: &str, repo: &str, prefix: &str) -> Result<String, Fail> {
        let needles: Vec<String> = query
            .split('|')
            .filter(|q| !q.trim().is_empty())
            .map(str::to_lowercase)
            .collect();
        if needles.is_empty() {
            return Err(Fail::Invalid("Empty query".into()));
        }
        let project = self.project(repo)?;
        let names = self.paths(repo, prefix)?;
        let matches = |text: &str| {
            let lower = text.to_lowercase();
            needles.iter().any(|n| lower.contains(n))
        };
        let (mut hits, mut total, mut binary) = (Vec::new(), 0, Vec::new());
        for batch in names.chunks(1000) {
            let committed: Vec<&str> = batch
                .iter()
                .map(String::as_str)
                .filter(|p| self.candidate(repo, p).is_none())
                .collect();
            let contents = project.blobs(&committed)?;
            for path in batch {
                let raw: &[u8] = match self.candidate(repo, path).and_then(Value::as_str) {
                    Some(text) => text.as_bytes(),
                    None => contents.get(path.as_str()).map_or(&[], Vec::as_slice),
                };
                if raw.contains(&0) {
                    binary.push(path.as_str());
                    continue;
                }
                let text = String::from_utf8_lossy(raw);
                if !matches(&text) {
                    continue;
                }
                for (number, line) in lines(&text).into_iter().enumerate() {
                    if !matches(line) {
                        continue;
                    }
                    total += 1;
                    if hits.len() < 80 {
                        let mut line = line.trim().to_owned();
                        if count(&line) > 200 {
                            line = format!(
                                "{} [PARTIAL line: 200 of {} characters shown; read_file to see it]",
                                head(&line, 200),
                                count(&line)
                            );
                        }
                        hits.push(format!("{path}:{}: {line}", number + 1));
                    }
                }
            }
        }
        let mut notes = Vec::new();
        if total > hits.len() {
            notes.push(format!(
                "[truncated: showing {} of {total} matching lines; narrow the query or prefix]",
                hits.len()
            ));
        }
        let below = format!("{}/", prefix.trim_matches('/'));
        let excluded = project
            .entries
            .iter()
            .filter(|(p, e)| {
                (e.0 == "100644" || e.0 == "100755")
                    && !safe(p)
                    && (prefix.is_empty() || p.starts_with(&below))
            })
            .count();
        if excluded > 0 {
            notes.push(format!(
                "[not searched: {excluded} files withheld for sensitive or unsupported path names]"
            ));
        }
        if let Some(first) = binary.first() {
            notes.push(format!(
                "[not searched: {} binary files, for example {first}]",
                binary.len()
            ));
        }
        let found = if !hits.is_empty() {
            hits.join("\n")
        } else if !binary.is_empty() || excluded > 0 {
            "No matches in the searched text files".into()
        } else {
            "No matches".into()
        };
        notes.insert(0, found);
        Ok(notes.join("\n"))
    }

    fn index(&self, repo: &str) -> Result<(Vec<(String, Indexed)>, usize), Fail> {
        const SUFFIXES: [&str; 14] = [
            "py", "rs", "js", "ts", "tsx", "jsx", "go", "c", "h", "cpp", "java", "sh", "md", "toml",
        ];
        let project = self.project(repo)?;
        let mut candidates: Vec<&str> = project
            .entries
            .iter()
            .filter(|(p, e)| {
                let suffix = Path::new(p)
                    .extension()
                    .and_then(|x| x.to_str())
                    .unwrap_or("");
                (SUFFIXES.contains(&suffix) || suffix == "json")
                    && (e.0 == "100644" || e.0 == "100755")
            })
            .map(|(p, _)| p.as_str())
            .collect();
        let omitted = candidates.len().saturating_sub(MAX_INDEXED);
        candidates.truncate(MAX_INDEXED);
        let mut files = Vec::new();
        for batch in candidates.chunks(500) {
            let contents = project.blobs(batch)?;
            for path in batch {
                let Some(raw) = contents.get(*path).filter(|r| r.len() <= 400_000) else {
                    continue;
                };
                let Ok(text) = std::str::from_utf8(raw) else {
                    continue;
                };
                if text.contains('\0') || secret(text) {
                    continue;
                }
                let symbols = SYMBOL
                    .captures_iter(text)
                    .take(80)
                    .map(|m| m[1].to_owned())
                    .collect();
                files.push((
                    (*path).to_owned(),
                    Indexed {
                        symbols,
                        imports: imports(path, text),
                    },
                ));
            }
        }
        Ok((files, omitted))
    }

    fn find_symbol(&self, name: &str, repo: &str) -> Result<String, Fail> {
        let (index, omitted) = self.index(repo)?;
        let needle = name.to_lowercase();
        let found: Vec<(&str, &str)> = index
            .iter()
            .flat_map(|(path, item)| {
                item.symbols
                    .iter()
                    .map(move |s| (path.as_str(), s.as_str()))
            })
            .filter(|(path, symbol)| symbol.to_lowercase().contains(&needle) && safe(path))
            .collect();
        let extra = found.len().saturating_sub(30);
        if found.is_empty() {
            return Ok("No definition matches; try search".into());
        }
        let stems: BTreeSet<String> = found
            .iter()
            .take(5)
            .filter_map(|(path, _)| {
                Path::new(path)
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
            })
            .collect();
        let users: Vec<&str> = index
            .iter()
            .filter(|(_, item)| {
                item.imports
                    .iter()
                    .any(|i| stems.contains(i.rsplit('.').next().unwrap_or("")))
            })
            .map(|(path, _)| path.as_str())
            .collect();
        let mut rows: Vec<String> = found
            .iter()
            .take(30)
            .map(|(p, s)| format!("{p}: {s}"))
            .collect();
        if omitted > 0 {
            rows.push(format!(
                "[index incomplete: {omitted} files not indexed; use search]"
            ));
        }
        if extra > 0 {
            rows.push(format!(
                "[truncated: {extra} more definitions; search for the exact name]"
            ));
        }
        if !users.is_empty() {
            let more = if users.len() > 15 {
                format!(" [truncated: {} more importers]", users.len() - 15)
            } else {
                String::new()
            };
            rows.push(format!(
                "imported by: {}{more}",
                users[..users.len().min(15)].join(", ")
            ));
        }
        Ok(rows.join("\n"))
    }

    fn read_file(
        &mut self,
        path: &str,
        repo: &str,
        start: i64,
        length: i64,
    ) -> Result<String, Fail> {
        let content = self.text(repo, path)?;
        if repo == MAIN {
            self.reads.insert(path.to_owned());
        }
        let key = format!("{repo}\0{path}\0{start}\0{length}");
        let digest = {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            content.hash(&mut hasher);
            hasher.finish()
        };
        if self.seen.get(&key) == Some(&digest) {
            // Once per range: a second request gets the text again.
            self.seen.remove(&key);
            return Ok(format!(
                "[unchanged since your earlier read of {path}; ask again only if you no longer have it]"
            ));
        }
        self.seen.insert(key, digest);
        let rows = lines(&content);
        let start = start.max(1) as usize;
        let length = length.clamp(1, 800) as usize;
        let first = (start - 1).min(rows.len());
        let mut part = rows[first..(first + length).min(rows.len())].join("\n");
        if count(&part) > MAX_OUTPUT && head(&part, MAX_OUTPUT).contains('\n') {
            let kept = head(&part, MAX_OUTPUT);
            part = kept[..kept.rfind('\n').unwrap_or(0)].to_owned();
        } else if count(&part) > MAX_OUTPUT {
            part = part.split('\n').next().unwrap_or("").to_owned();
        }
        let shown = part.matches('\n').count() + 1;
        if start + shown - 1 < rows.len() {
            part.push_str(&format!(
                "\n[lines {start}-{} of {}]",
                start + shown - 1,
                rows.len()
            ));
        }
        Ok(part)
    }

    fn read_output(&self, id: &str, offset: i64) -> Result<String, Fail> {
        let text = load_artifact_text(&self.directory, id)?;
        let offset = offset.max(0) as usize;
        let size = self.output_limit.saturating_sub(300).max(500);
        let total = count(&text);
        let part: String = text.chars().skip(offset).take(size).collect();
        let end = offset + count(&part);
        let rest = if end < total {
            format!("; next offset={end}")
        } else {
            "; end".into()
        };
        Ok(format!(
            "{part}\n[characters {offset}-{end} of {total}{rest}]"
        ))
    }

    fn git_history(&self, repo: &str, path: &str, commit: &str) -> Result<String, Fail> {
        let project = self.project(repo)?;
        if !path.is_empty() {
            check_path(path)?;
        }
        let lossy = |raw: Vec<u8>| String::from_utf8_lossy(&raw).into_owned();
        if !commit.is_empty() {
            let hex = (4..=64).contains(&commit.len())
                && commit
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
            if !hex {
                return Err(Fail::Invalid("Give a hexadecimal commit ID".into()));
            }
            let mut shown = git::git(
                &project.root,
                &[
                    "show",
                    "-s",
                    "--format=%h %ad %s%n%n%b",
                    "--date=short",
                    commit,
                ],
            )?;
            let files = lossy(git::git(
                &project.root,
                &[
                    "diff-tree",
                    "--no-commit-id",
                    "--name-only",
                    "-r",
                    "--root",
                    "-z",
                    commit,
                ],
            )?);
            let names: Vec<&str> = files
                .split('\0')
                .filter(|p| !p.is_empty() && safe(p) && (path.is_empty() || *p == path))
                .collect();
            shown.push(b'\n');
            if !names.is_empty() {
                let mut arguments = vec![
                    "show",
                    "--format=",
                    "--no-ext-diff",
                    "--no-textconv",
                    commit,
                    "--",
                ];
                arguments.extend(names);
                shown.extend(git::git(&project.root, &arguments)?);
            }
            return Ok(lossy(shown));
        }
        let mut arguments = vec![
            "log",
            "-30",
            "--format=%h %ad %s",
            "--date=short",
            project.revision.as_str(),
            "--",
        ];
        if !path.is_empty() {
            arguments.push(path);
        }
        let log = lossy(git::git(&project.root, &arguments)?);
        Ok(if log.is_empty() {
            "No history".into()
        } else {
            log
        })
    }

    fn run_command(&mut self, argv: &Value, repo: &str, timeout: i64) -> Result<String, Fail> {
        let words: Option<Vec<String>> = argv
            .as_array()
            .filter(|a| !a.is_empty())
            .and_then(|a| a.iter().map(|w| w.as_str().map(str::to_owned)).collect());
        // Python measures the spaced JSON form.
        let words = words
            .filter(|w| encode(argv).len() + w.len() - 1 <= 4000)
            .ok_or_else(|| Fail::Invalid("argv must be a short list of strings".into()))?;
        let ceiling = if self.specifications.is_empty() {
            180
        } else {
            900
        };
        let log = self.directory.join("agent-command.log");
        let ran = self.run(
            &words,
            timeout.min(ceiling).max(1) as f64,
            &log,
            repo,
            false,
        )?;
        let elapsed = ran.receipt["elapsed"].as_f64().unwrap_or(0.0);
        let elapsed = if elapsed.fract() == 0.0 {
            format!("{elapsed:.1}")
        } else {
            elapsed.to_string()
        };
        Ok(format!(
            "exit {} in {elapsed}s\n{}",
            ran.receipt["exit_code"],
            String::from_utf8_lossy(&ran.output)
        ))
    }

    /// The permission broker for every change to the candidate.
    pub(super) fn authorize_write(&self, repo: &str, path: &str) -> Result<(), Fail> {
        let project = self.project(repo)?;
        let refuse = |why: String| Err(Fail::Invalid(why));
        if self.read_only {
            return refuse(
                "This is the investigation phase; edits are accepted in the implementation phase"
                    .into(),
            );
        }
        project.validate_path(path)?;
        let existing = project.entries.contains_key(path);
        let named = repo == MAIN
            && self.rules.iter().any(|r| {
                path == r
                    || path
                        .strip_prefix(r.as_str())
                        .is_some_and(|rest| rest.starts_with('/'))
            });
        if named || (protected(path, &[]) && (existing || CONFIGURATION.is_match(path))) {
            return refuse(format!(
                "{path} is protected by the acceptance criteria and cannot be changed"
            ));
        }
        let top = path.split('/').next().unwrap_or(path);
        let below = format!("{top}/");
        let taken = project
            .entries
            .keys()
            .any(|p| p == top || p.starts_with(&below));
        if !taken && SHADOWABLE.contains(&top.strip_suffix(".py").unwrap_or(top)) {
            return refuse(format!(
                "A new top-level {top} would shadow a module the verifier imports"
            ));
        }
        if !self.writable.is_empty() && (repo != MAIN || !self.writable.iter().any(|w| w == path)) {
            let mut allowed = self.writable.clone();
            allowed.sort();
            return refuse(format!(
                "The operator restricted edits to: {}",
                allowed.join(", ")
            ));
        }
        Ok(())
    }

    pub fn put(&mut self, repo: &str, path: &str, content: Option<&str>) -> Result<(), Fail> {
        if content.is_some_and(|c| c.len() > MAX_SOURCE || c.contains('\0') || secret(c)) {
            return Err(Fail::Invalid(
                "Content is oversized, binary or credential-like".into(),
            ));
        }
        let committed = self
            .project(repo)?
            .entries
            .get(path)
            .map(|e| (self.project(repo).map(|p| p.root.clone()), e.2.clone()));
        let blob = || -> Result<Option<Vec<u8>>, Fail> {
            match &committed {
                Some((root, oid)) => {
                    let root = root.as_ref().map_err(|e| Fail::Invalid(e.to_string()))?;
                    Ok(Some(git::git(root, &["cat-file", "blob", oid])?))
                }
                None => Ok(None),
            }
        };
        if let Some(content) = content
            && NOTICE.is_match(content)
        {
            let before = match self.candidate(repo, path).and_then(Value::as_str) {
                Some(text) => text.to_owned(),
                None => String::from_utf8_lossy(&blob()?.unwrap_or_default()).into_owned(),
            };
            if NOTICE.find_iter(content).count() > NOTICE.find_iter(&before).count() {
                return Err(Fail::Invalid(format!(
                    "{path}: the content carries a PARTIAL notice from truncated tool output. Read \
                     the whole file before replacing it."
                )));
            }
        }
        let known = committed.is_some();
        let unchanged = known
            && self.candidate(repo, path).is_none()
            && content.is_some_and(|c| blob().is_ok_and(|b| b.as_deref() == Some(c.as_bytes())));
        if unchanged {
            return Ok(());
        }
        let files = self.overlay.get_mut(repo).and_then(Value::as_object_mut);
        let Some(files) = files else {
            return Err(Fail::Invalid("Repository is not authorized".into()));
        };
        if content.is_none() && !known {
            files.shift_remove(path);
        } else {
            files.insert(path.to_owned(), content.map_or(Value::Null, Value::from));
        }
        let total: usize = self
            .overlay
            .values()
            .filter_map(Value::as_object)
            .map(Map::len)
            .sum();
        if total > self.max_files {
            return Err(Fail::Invalid(format!(
                "Candidate exceeds {} changed files",
                self.max_files
            )));
        }
        if self.persist {
            // Persisted before the model is told it happened.
            atomic(
                &self.directory.join("agent-overlay.json"),
                encode(&Value::Object(self.overlay.clone())).as_bytes(),
            )?;
        }
        Ok(())
    }

    fn dispatch(&mut self, name: &str, args: &Map<String, Value>) -> Result<String, Fail> {
        check_arguments(name, args)?;
        let text = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or("");
        let number =
            |key: &str, default: i64| args.get(key).and_then(Value::as_i64).unwrap_or(default);
        let repo = args
            .get("repo")
            .and_then(Value::as_str)
            .unwrap_or(MAIN)
            .to_owned();
        let path = text("path").to_owned();
        match name {
            "list_files" => self.list_files(&repo, text("prefix")),
            "search" => self.search(text("query"), &repo, text("prefix")),
            "find_symbol" => self.find_symbol(text("name"), &repo),
            "read_file" => self.read_file(&path, &repo, number("start", 1), number("lines", 400)),
            "read_output" => self.read_output(text("id"), number("offset", 0)),
            "git_history" => self.git_history(&repo, &path, text("commit")),
            "run_command" => self.run_command(
                args.get("argv").unwrap_or(&Value::Null),
                &repo,
                number("timeout", 60),
            ),
            "write_file" => {
                self.authorize_write(&repo, &path)?;
                let content = text("content");
                self.put(&repo, &path, Some(content))?;
                Ok(format!("wrote {path} ({} characters)", count(content)))
            }
            "replace_in_file" => {
                self.authorize_write(&repo, &path)?;
                let value = self.text(&repo, &path)?;
                let old = text("old");
                let found = if old.is_empty() {
                    0
                } else {
                    value.matches(old).count()
                };
                if found != 1 {
                    return Err(Fail::Invalid(format!(
                        "`old` must occur exactly once (found {found})"
                    )));
                }
                let value = value.replacen(old, text("new"), 1);
                self.put(&repo, &path, Some(&value))?;
                Ok(format!("edited {path}"))
            }
            "delete_file" => {
                self.authorize_write(&repo, &path)?;
                self.text(&repo, &path)?;
                self.put(&repo, &path, None)?;
                Ok(format!("deleted {path}"))
            }
            _ => Err(Fail::Invalid("Unknown tool".into())),
        }
    }

    /// Returns success and text. Errors go back to the model so that it can correct itself.
    pub fn call(
        &mut self,
        name: &str,
        args: &Value,
        exhausted: bool,
        pressure: bool,
    ) -> Result<(bool, String), Fail> {
        self.calls += 1;
        let empty = Map::new();
        let args = args.as_object().unwrap_or(&empty);
        let target: String = ["path", "query", "argv", "prefix"]
            .iter()
            .find_map(|k| args.get(*k).filter(truthy))
            .map(label)
            .unwrap_or_default();
        let target: String = target.chars().take(120).collect();
        let (ok, mut text) = if self.repeats.values().copied().max().unwrap_or(0) >= 8 {
            (false, "Loop detected: the same call kept returning the same result. Return your final result now.".to_owned())
        } else if self.calls > self.max_calls || exhausted {
            (
                false,
                "Tool budget exhausted. Stop calling tools and return your final result now."
                    .to_owned(),
            )
        } else {
            let outcome = self
                .dispatch(name, args)
                .and_then(|out| clip(&out, self.output_limit, Some(&self.directory)));
            match outcome {
                Ok(text) => (true, text),
                Err(Fail::Interrupted) => return Err(Fail::Interrupted),
                Err(error) => (false, clip(&error.to_string(), 600, Some(&self.directory))?),
            }
        };
        let writes = ["write_file", "replace_in_file", "delete_file"].contains(&name);
        let repeated = if writes && ok {
            self.repeats.clear();
            1
        } else {
            let arguments: BTreeMap<&String, &Value> = args.iter().collect();
            let key = format!(
                "{name}|{arguments:?}|{ok}|{}",
                DURATION.replace_all(&text, "")
            );
            let seen = self.repeats.entry(sha256(key.as_bytes())).or_insert(0);
            *seen += 1;
            *seen
        };
        if repeated >= 4 {
            text.push_str(&format!(
                "\n[This exact call has returned this result {repeated} times. Change approach.]"
            ));
        }
        if ok && pressure {
            text.push_str(
                "\n[AutoRouter: over 80% of the task's token budget is used. Finish now.]",
            );
        }
        self.log.push((name.to_owned(), ok));
        let receipt = json!({"tool": name, "target": target, "ok": ok, "chars": count(&text)});
        fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(self.directory.join("agent-tools.jsonl"))
            .and_then(|mut f| writeln!(f, "{}", encode(&receipt)))
            .map_err(|e| Fail::Runtime(e.to_string()))?;
        Ok((ok, text))
    }

    /// repository -> sorted changed paths, for repositories with any.
    pub fn changed(&self) -> Vec<(String, Vec<String>)> {
        self.overlay
            .iter()
            .filter_map(|(name, files)| {
                let mut paths: Vec<String> = files.as_object()?.keys().cloned().collect();
                paths.sort();
                (!paths.is_empty()).then(|| (name.clone(), paths))
            })
            .collect()
    }

    pub fn changed_json(&self) -> Value {
        let map: Map<String, Value> = self
            .changed()
            .into_iter()
            .map(|(k, v)| (k, v.into()))
            .collect();
        map.into()
    }
}
