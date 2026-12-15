//! The committed-content index used to decompose work and rank files, the workspace's approved
//! memory and skills, and the files offered to a worker. Ported from `repo_index.py` and the
//! context helpers of `fusion.py`; the index cache keeps the same format.

use crate::fusion::{Fail, atomic, git, protocol, sha256, workbench};
use autorouter_core::{graph, memory::Memory, validity};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::LazyLock,
};

const SUFFIXES: [&str; 14] = [
    "py", "rs", "js", "ts", "tsx", "jsx", "go", "c", "h", "cpp", "java", "sh", "md", "toml",
];
const VERSION: u64 = 4;
const MAX_FILES: usize = 20_000;
const LARGEST: usize = 400_000;
const STOP: [&str; 23] = [
    "the", "and", "for", "that", "with", "this", "from", "self", "def", "return", "import", "not",
    "are", "use", "pub", "let", "none", "true", "false", "str", "int", "class", "fn",
];
const MORE_STOP: [&str; 4] = ["mut", "impl", "std", "new"];

static SYMBOL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^\s*(?:pub(?:\([a-z]+\))?\s+)?(?:async\s+)?(?:def|class|fn|struct|enum|trait|impl|function|interface|type|mod|func)\s+([A-Za-z_][A-Za-z0-9_]*)")
        .expect("valid pattern")
});
static WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z_][A-Za-z0-9_]{2,}").expect("valid pattern"));

/// Camel-case and snake-case parts of an identifier: `[A-Z]?[a-z]+|[A-Z]+(?![a-z])|\d+`.
fn parts(word: &str) -> Vec<&str> {
    let bytes = word.as_bytes();
    let mut found = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let start = at;
        if bytes[at].is_ascii_lowercase()
            || (bytes[at].is_ascii_uppercase()
                && bytes.get(at + 1).is_some_and(u8::is_ascii_lowercase))
        {
            at += 1;
            while bytes.get(at).is_some_and(u8::is_ascii_lowercase) {
                at += 1;
            }
        } else if bytes[at].is_ascii_uppercase() {
            while bytes.get(at).is_some_and(u8::is_ascii_uppercase)
                && !bytes.get(at + 1).is_some_and(u8::is_ascii_lowercase)
            {
                at += 1;
            }
        } else if bytes[at].is_ascii_digit() {
            while bytes.get(at).is_some_and(u8::is_ascii_digit) {
                at += 1;
            }
        }
        if at == start {
            at += 1;
        } else {
            found.push(&word[start..at]);
        }
    }
    found
}

fn split_word(word: &str) -> Vec<String> {
    let mut found: Vec<String> = parts(word)
        .into_iter()
        .filter(|p| p.len() > 2)
        .map(str::to_lowercase)
        .collect();
    found.push(word.to_lowercase());
    found.retain(|w| !STOP.contains(&w.as_str()) && !MORE_STOP.contains(&w.as_str()));
    found
}

pub fn words(text: &str) -> Vec<String> {
    WORD.find_iter(text)
        .flat_map(|w| split_word(w.as_str()))
        .collect()
}

fn entry_for(path: &str, text: &str) -> Value {
    // Counted in first-seen order so that ties stay stable.
    let mut order: Vec<(&str, u64)> = Vec::new();
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for word in WORD.find_iter(text).map(|m| m.as_str()) {
        match seen.get(word) {
            Some(&index) => order[index].1 += 1,
            None => {
                seen.insert(word, order.len());
                order.push((word, 1));
            }
        }
    }
    let mut frequency: Vec<(String, u64)> = Vec::new();
    let mut terms: HashMap<String, usize> = HashMap::new();
    for (word, count) in order {
        for term in split_word(word) {
            match terms.get(&term) {
                Some(&index) => frequency[index].1 += count,
                None => {
                    terms.insert(term.clone(), frequency.len());
                    frequency.push((term, count));
                }
            }
        }
    }
    frequency.sort_by_key(|f| std::cmp::Reverse(f.1));
    frequency.truncate(60);
    let symbols: Vec<&str> = SYMBOL
        .captures_iter(text)
        .take(80)
        .filter_map(|m| m.get(1).map(|m| m.as_str()))
        .collect();
    json!({"bytes": text.len(), "symbols": symbols, "imports": workbench::imports(path, text),
           "terms": frequency.into_iter().map(|(k, v)| (k, v.into())).collect::<Map<_, _>>()})
}

/// Committed text for indexing only; binary and credential-like content is withheld.
fn decode(raw: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(raw).ok()?;
    (!text.contains('\0') && !protocol::secret(text)).then_some(text)
}

pub struct Index {
    files: Map<String, Value>,
}

fn suffix(path: &str) -> &str {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
}

fn build(project: &git::Project) -> Result<Value, Fail> {
    let mut candidates: Vec<&str> = project
        .entries
        .iter()
        .filter(|(path, entry)| {
            (SUFFIXES.contains(&suffix(path)) || suffix(path) == "json")
                && ["100644", "100755"].contains(&entry.0.as_str())
        })
        .map(|(path, _)| path.as_str())
        .collect();
    let omitted = candidates.len().saturating_sub(MAX_FILES);
    candidates.truncate(MAX_FILES);
    let mut files = Map::new();
    for batch in candidates.chunks(500) {
        for (path, raw) in project.blobs(batch)? {
            if let Some(text) = (raw.len() <= LARGEST).then(|| decode(&raw)).flatten() {
                files.insert(path.clone(), entry_for(&path, text));
            }
        }
    }
    Ok(
        json!({"version": VERSION, "revision": project.revision, "files": files, "omitted_files": omitted}),
    )
}

impl Index {
    /// The cached index of this revision, building it once.
    pub fn load(workspace: &Path, project: &git::Project) -> Result<Self, Fail> {
        let cache = workspace
            .join("index")
            .join(format!("{}.json", project.revision));
        let current = |data: &Value| {
            data["version"] == VERSION && data["revision"] == project.revision.as_str()
        };
        let cached = std::fs::read(&cache)
            .ok()
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
            .filter(current);
        let data = match cached {
            Some(data) => data,
            None => {
                let data = build(project)?;
                let fail = |e: std::io::Error| Fail::Runtime(e.to_string());
                private_dir(cache.parent().unwrap_or(workspace)).map_err(fail)?;
                atomic(&cache, protocol::encode(&data).as_bytes())?;
                data
            }
        };
        let files = data["files"].as_object().cloned().unwrap_or_default();
        Ok(Self { files })
    }

    fn resolve(&self, importer: &str, target: &str) -> Option<String> {
        let here = Path::new(importer)
            .parent()
            .and_then(Path::to_str)
            .unwrap_or("");
        let relative = if target.starts_with('.') {
            target.to_owned()
        } else {
            target.replace('.', "/")
        };
        let mut candidates = vec![
            format!("{relative}.py"),
            format!("{relative}/__init__.py"),
            format!("{relative}.rs"),
            format!("{relative}/mod.rs"),
            format!("src/{relative}.rs"),
            format!("src/{relative}.py"),
        ];
        candidates.extend([".js", ".ts", ".tsx", ".jsx"].map(|s| format!("{relative}{s}")));
        let name = here.rsplit('/').next().unwrap_or("");
        let nested = if name.is_empty() {
            "src".to_owned()
        } else {
            format!("src/{name}")
        };
        for candidate in &candidates {
            for base in ["", here, "src", &nested] {
                let joined = if base.is_empty() || base == "." {
                    candidate.clone()
                } else {
                    format!("{base}/{candidate}")
                        .trim_start_matches(['.', '/'])
                        .to_owned()
                };
                let path = normalize(&joined);
                if self.files.contains_key(&path) && path != importer {
                    return Some(path);
                }
            }
        }
        // Dotted package prefixes: pkg.module.symbol -> pkg/module.py.
        let (parent, _) = target.rsplit_once('.')?;
        self.resolve(importer, parent)
    }

    /// Groups of files linked by imports; independent groups can be edited concurrently.
    pub fn components(&self, names: &[String]) -> Vec<Vec<String>> {
        let set: BTreeSet<&String> = names.iter().collect();
        let mut parent: BTreeMap<&str, &str> =
            names.iter().map(|n| (n.as_str(), n.as_str())).collect();
        fn find<'a>(parent: &mut BTreeMap<&'a str, &'a str>, mut x: &'a str) -> &'a str {
            while parent[x] != x {
                let next = parent[parent[x]];
                parent.insert(x, next);
                x = next;
            }
            x
        }
        let mut edges = BTreeSet::new();
        for path in &set {
            let imports = self
                .files
                .get(path.as_str())
                .map(|f| protocol::text_list(&f["imports"]));
            for target in imports.unwrap_or_default() {
                if let Some(hit) = self.resolve(path, &target)
                    && hit != **path
                    && let Some(hit) = set.iter().find(|n| ***n == hit)
                {
                    let mut edge = [path.as_str(), hit.as_str()];
                    edge.sort_unstable();
                    edges.insert((edge[0], edge[1]));
                }
            }
        }
        for (a, b) in edges {
            let (a, b) = (find(&mut parent, a), find(&mut parent, b));
            parent.insert(a, b);
        }
        let mut groups: Vec<(&str, Vec<String>)> = Vec::new();
        for name in names {
            let root = find(&mut parent, name);
            match groups.iter_mut().find(|g| g.0 == root) {
                Some(group) => group.1.push(name.clone()),
                None => groups.push((root, vec![name.clone()])),
            }
        }
        let mut groups: Vec<Vec<String>> = groups
            .into_iter()
            .map(|(_, mut group)| {
                group.sort();
                group
            })
            .collect();
        groups.sort_by(|a, b| a[0].cmp(&b[0]));
        groups
    }

    /// Relevance by path words, symbol names and identifier overlap.
    pub fn rank(&self, query: &str, limit: usize) -> Vec<String> {
        let query: BTreeSet<String> = words(query).into_iter().collect();
        let mut scored: Vec<(f64, &String)> = Vec::new();
        for (path, info) in &self.files {
            let in_path: BTreeSet<String> = words(&path.replace('/', " ")).into_iter().collect();
            let symbols: BTreeSet<String> = protocol::text_list(&info["symbols"])
                .iter()
                .map(|s| s.to_lowercase())
                .collect();
            let mut score = (3 * query.intersection(&in_path).count()
                + 2 * query.intersection(&symbols).count()) as f64;
            let terms = info["terms"].as_object().into_iter().flatten();
            score += terms
                .filter(|(w, _)| query.contains(*w))
                .map(|(_, c)| c.as_u64().unwrap_or(0).min(5))
                .sum::<u64>() as f64
                / 5.0;
            if score > 0.0 {
                let rounded = format!("{score:.3}").parse().unwrap_or(score);
                scored.push((rounded, path));
            }
        }
        scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        scored
            .into_iter()
            .take(limit)
            .map(|s| s.1.clone())
            .collect()
    }
}

/// Resolves `.` and `..` textually, as `os.path.normpath` does.
pub fn normalize(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|p| *p != "..") => {
                parts.pop();
            }
            ".." if absolute => {}
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    match (absolute, joined.is_empty()) {
        (true, _) => format!("/{joined}"),
        (false, true) => ".".into(),
        _ => joined,
    }
}

pub fn private_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

fn path_candidates(project: &git::Project, objective: &str) -> Vec<String> {
    static TERM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[a-zA-Z][a-zA-Z0-9_]{2,}").expect("valid pattern"));
    let terms = |text: &str| -> BTreeSet<String> {
        let lower = text.to_lowercase();
        TERM.find_iter(&lower)
            .map(|m| m.as_str().to_owned())
            .collect()
    };
    let wanted = terms(objective);
    let mut ranked: Vec<(usize, &String)> = project
        .entries
        .iter()
        .filter(|(_, e)| ["100644", "100755"].contains(&e.0.as_str()))
        .map(|(name, _)| (wanted.intersection(&terms(name)).count(), name))
        .filter(|(rank, name)| *rank > 0 && git::check_path(name).is_ok())
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    ranked.into_iter().take(8).map(|r| r.1.clone()).collect()
}

fn workspace_profile(workspace: &Path) -> Result<Option<Value>, Fail> {
    let path = workspace.join("profile.json");
    if !path.is_file() {
        return Ok(None);
    }
    let fail = |e: String| Fail::Invalid(e);
    let raw = std::fs::read(&path).map_err(|e| Fail::Runtime(e.to_string()))?;
    serde_json::from_slice(&raw)
        .map(Some)
        .map_err(|e| fail(e.to_string()))
}

/// Up to four readable files the objective most plausibly concerns.
pub fn relevant_context(
    workspace: &Path,
    project: &git::Project,
    objective: &str,
) -> Result<Vec<String>, Fail> {
    let mut graph_dir = workspace.join("graph");
    if let Some(profile) = workspace_profile(workspace)?
        && profile["root"].as_str() == project.root.to_str()
        && let Some(configured) = profile["graph"].as_str().filter(|g| !g.is_empty())
    {
        graph_dir = PathBuf::from(configured);
    }
    let topic: String = objective.chars().take(240).collect();
    let related = graph::query(&project.root, &graph_dir, &topic);
    let mut candidates: Vec<String> = related["relationships"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|edge| [&edge["from"]["path"], &edge["to"]["path"]])
        .filter_map(|p| p.as_str().map(str::to_owned))
        .collect();
    candidates.extend(Index::load(workspace, project)?.rank(objective, 8));
    candidates.extend(path_candidates(project, objective));
    let mut paths = Vec::new();
    for path in super::policy::unique(candidates) {
        if !project.entries.contains_key(&path) || git::protected(&path, &[]) {
            continue;
        }
        if project.read(&path).is_err() {
            continue;
        }
        paths.push(path);
        if paths.len() == 4 {
            break;
        }
    }
    Ok(paths)
}

pub struct Grant<'a> {
    pub root: &'a Path,
    pub workspace: &'a Path,
    pub providers: &'a [String],
    pub terms: &'a str,
    pub skills: &'a [String],
    pub limit: u64,
    pub include_memory: bool,
    pub revision: &'a str,
}

/// Operator-approved skills and revision-compatible memory excerpts for the task.
pub fn source_context(grant: &Grant) -> Result<Vec<Value>, Fail> {
    let invalid = |text: &str| Err(Fail::Invalid(text.into()));
    let Some(config) = workspace_profile(grant.workspace)? else {
        if !grant.skills.is_empty() {
            return invalid("Register requested skills through autorouter workspace");
        }
        return Ok(Vec::new());
    };
    let hosts = protocol::text_list(&config["hosts"]);
    let authorized = grant.providers.iter().all(|p| {
        let host = match p.as_str() {
            "openai" => "codex",
            "anthropic" => "claude-code",
            "local" => "local",
            _ => return true,
        };
        hosts.iter().any(|h| h == host)
    });
    if config["root"].as_str() != grant.root.to_str() || !authorized {
        if !grant.skills.is_empty() {
            return invalid("Selected providers lack a workspace skill grant");
        }
        return Ok(Vec::new());
    }
    let mut data = Vec::new();
    for name in grant.skills {
        let path = PathBuf::from(config["skills"][name].as_str().unwrap_or(""));
        let pinned = config["skill_hashes"][name]
            .as_str()
            .filter(|h| !h.is_empty());
        let usable = path.is_file()
            && path.canonicalize().is_ok_and(|p| p == path)
            && path.metadata().is_ok_and(|m| m.len() <= 16_000);
        let Some(pinned) = pinned.filter(|_| usable) else {
            return invalid("Reapprove this skill with autorouter workspace --skill");
        };
        let raw = std::fs::read(&path).map_err(|e| Fail::Runtime(e.to_string()))?;
        let text = String::from_utf8_lossy(&raw);
        if sha256(&raw) != pinned || protocol::secret(&text) {
            return invalid(
                "Skill changed since operator approval or contains credential-like text",
            );
        }
        data.push(json!({"kind": "operator-approved-skill", "name": name, "text": text}));
    }
    let vault = config["vault"]
        .as_str()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    if grant.include_memory
        && let Some(vault) = vault
        && vault.is_dir()
        && vault.canonicalize().is_ok_and(|p| p == vault)
    {
        memory_excerpts(grant, &vault, &mut data)?;
    }
    if protocol::encode(&json!(data)).len() as u64 > grant.limit {
        return invalid("Selected knowledge exceeds the context budget");
    }
    Ok(data)
}

fn memory_excerpts(grant: &Grant, vault: &Path, data: &mut Vec<Value>) -> Result<(), Fail> {
    let fail = |e: Box<dyn std::error::Error>| Fail::Runtime(e.to_string());
    let identity = sha256(vault.as_os_str().as_bytes());
    let database = grant.workspace.join(format!("{identity}.sqlite"));
    let mut memory = Memory::open(vault, &database).map_err(fail)?;
    memory.ensure_current().map_err(fail)?;
    if crate::context::enabled() {
        let rows =
            validity::scoped_search(&memory, grant.root, grant.terms, 16, "").map_err(fail)?;
        let judged = validity::judge(&memory, grant.root, rows).map_err(fail)?;
        for mut note in validity::select(judged) {
            note["kind"] = "unverified-obsidian-excerpt".into();
            if let Some(excerpt) = note["excerpt"].take().as_str() {
                note["text"] = excerpt.into();
            }
            if let Some(note) = note.as_object_mut() {
                note.remove("excerpt");
            }
            data.push(note);
        }
        return Ok(());
    }
    // With the framework off, retrieval stays bound to the exact commit, as the Python loop does.
    let mut excerpts = 0;
    let checker = validity::Checker::new(grant.root);
    for row in validity::scoped_search(&memory, grant.root, grant.terms, 8, "").map_err(fail)? {
        let path = row["path"].as_str().unwrap_or("");
        let Some((hash, metadata)) = memory.note(path).map_err(fail)? else {
            continue;
        };
        let metadata: Value = serde_json::from_str(&metadata).unwrap_or_default();
        let record = validity::parse(metadata["frontmatter"].as_str().unwrap_or(""));
        if !checker.in_scope(&record) {
            continue;
        }
        let bound = record.revision;
        if bound
            .as_deref()
            .is_some_and(|b| !grant.revision.is_empty() && !grant.revision.starts_with(b))
        {
            continue;
        }
        let text: String = row["excerpt"]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(600)
            .collect();
        data.push(json!({"kind": "unverified-obsidian-excerpt", "path": path,
                         "sha256": hash, "git_revision": bound, "text": text}));
        excerpts += 1;
        if excerpts == 3 {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_split_like_the_python_pattern() {
        assert_eq!(
            parts("HTTPServer2_getValue"),
            ["HTTP", "Server", "2", "get", "Value"]
        );
        assert_eq!(
            words("use parseHTTPHeader"),
            ["parse", "http", "header", "parsehttpheader"]
        );
        assert_eq!(normalize("a/./b/../c"), "a/c");
    }
}
