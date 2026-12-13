//! Bounded retrieval from Graphify's local, rebuildable project indexes.
use crate::rpc::Result;
use md5::Md5;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const GRAPH_LIMIT: u64 = 128 * 1024 * 1024;
const MANIFEST_LIMIT: u64 = 4 * 1024 * 1024;
const SOURCE_LIMIT: u64 = 8 * 1024 * 1024;

fn read_json(path: &Path, limit: u64) -> Option<Value> {
    let mut data = Vec::new();
    File::open(path)
        .ok()?
        .take(limit + 1)
        .read_to_end(&mut data)
        .ok()?;
    (data.len() as u64 <= limit)
        .then(|| serde_json::from_slice(&data).ok())
        .flatten()
}

fn identity(directory: &Path) -> std::io::Result<[[i128; 3]; 2]> {
    let stamp = |name: &str, limit| {
        let meta = fs::metadata(directory.join(name))?;
        if meta.len() > limit {
            return Err(std::io::Error::other("Graph exceeds the retrieval limit"));
        }
        let nanos = i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec());
        Ok([i128::from(meta.ino()), i128::from(meta.len()), nanos])
    };
    let graph = stamp("graph.json", GRAPH_LIMIT)?;
    let manifest = stamp("manifest.json", MANIFEST_LIMIT)?;
    let receipt = read_json(&directory.join(".graphify_build_state.json"), 16 * 1024)
        .ok_or_else(|| std::io::Error::other("Missing build receipt"))?;
    if receipt["graph_size"].as_i64().map(i128::from) != Some(graph[1])
        || receipt["graph_mtime_ns"].as_i64().map(i128::from) != Some(graph[2])
    {
        return Err(std::io::Error::other(
            "Graph differs from its build receipt",
        ));
    }
    Ok([graph, manifest])
}

fn health(root: &Path, directory: &Path) -> Value {
    let marker = match fs::read_to_string(directory.join(".graphify_root")) {
        Ok(marker) => marker,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return json!({"status": "missing"});
        }
        Err(_) => return json!({"status": "unavailable"}),
    };
    if Path::new(marker.trim()) != root {
        return json!({"status": "wrong-root"});
    }
    if let Err(error) = identity(directory) {
        let status = if error.kind() == std::io::ErrorKind::NotFound {
            "missing"
        } else {
            "unavailable"
        };
        return json!({"status": status});
    }
    let indexed = fs::metadata(directory.join("manifest.json"))
        .map(|m| m.mtime() as f64 + m.mtime_nsec() as f64 / 1e9)
        .unwrap_or_default();
    json!({"status": "available", "graph": directory.join("graph.json"), "indexed_at": indexed})
}

fn terms(text: &str) -> BTreeSet<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_ascii_lowercase() && !c.is_ascii_digit())
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect()
}

fn key(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

/// A relationship is reported only while its cited source still matches what was indexed.
fn source(root: &Path, manifest: &Value, row: &Value) -> Option<Value> {
    let name = row["source_file"].as_str().filter(|n| !n.is_empty())?;
    let relative = Path::new(name);
    if !relative
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return None;
    }
    let path = root.join(relative);
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || !path.canonicalize().ok()?.starts_with(root) {
        return None;
    }
    let entry = entry(root, manifest, name)?;
    let mtime = meta.mtime() as f64 + meta.mtime_nsec() as f64 / 1e9;
    if (entry["mtime"].as_f64()? - mtime).abs() > 1e-6 {
        return None;
    }
    let digest = ["sha256", "ast_hash", "semantic_hash"]
        .iter()
        .find_map(|k| entry[*k].as_str().filter(|d| !d.is_empty()));
    if let Some(digest) = digest {
        if meta.len() > SOURCE_LIMIT {
            return None;
        }
        let data = fs::read(&path).ok()?;
        // Graphify's ast_hash and semantic_hash are MD5 content checks, not trust signatures.
        let actual = if digest.len() == 32 {
            format!("{:x}", Md5::digest(&data))
        } else {
            format!("{:x}", Sha256::digest(&data))
        };
        if actual != digest {
            return None;
        }
    }
    Some(json!({"path": name, "location": row["source_location"]}))
}

fn entry<'a>(root: &Path, manifest: &'a Value, name: &str) -> Option<&'a Value> {
    let prefixed = format!("{}/{name}", root.file_name()?.to_string_lossy());
    manifest
        .get(name)
        .filter(|v| v.is_object())
        .or_else(|| manifest.get(&prefixed))
}

pub(crate) fn query(root: &Path, directory: &Path, topic: &str) -> Value {
    let mut report = health(root, directory);
    if report["status"] != "available" {
        report["relationships"] = json!([]);
        return report;
    }
    lookup(root, directory, topic, report)
        .unwrap_or_else(|| json!({"status": "unavailable", "relationships": []}))
}

fn lookup(root: &Path, directory: &Path, topic: &str, mut report: Value) -> Option<Value> {
    let before = identity(directory).ok()?;
    let graph = read_json(&directory.join("graph.json"), GRAPH_LIMIT)?;
    let manifest = read_json(&directory.join("manifest.json"), MANIFEST_LIMIT)?;
    let nodes: HashMap<String, &Value> = graph["nodes"]
        .as_array()?
        .iter()
        .map(|n| (key(&n["id"]), n))
        .collect();
    let links = graph["links"].as_array()?;
    if identity(directory).ok()? != before {
        return Some(json!({"status": "updating", "relationships": []}));
    }
    let wanted = terms(topic);
    if wanted.is_empty() {
        report["relationships"] = json!([]);
        return Some(report);
    }
    let exact = topic.to_lowercase();
    let scores: HashMap<&str, (bool, usize)> = nodes
        .iter()
        .filter_map(|(id, node)| {
            let label = node["label"].as_str()?.to_lowercase();
            let count = terms(&label).intersection(&wanted).count();
            (count > 0).then(|| {
                let named = label.trim_end_matches(['(', ')']) == exact;
                (id.as_str(), (named, count))
            })
        })
        .collect();
    let mut closest: Vec<_> = scores.keys().copied().collect();
    closest.sort_by(|a, b| scores[b].cmp(&scores[a]).then_with(|| b.cmp(a)));
    closest.truncate(10);
    let closest: BTreeSet<&str> = closest.into_iter().collect();
    let mut found = Vec::new();
    let mut stale = false;
    for edge in links {
        let (start, end) = (key(&edge["source"]), key(&edge["target"]));
        if !closest.contains(start.as_str()) && !closest.contains(end.as_str()) {
            continue;
        }
        let (Some(from), Some(to)) = (nodes.get(&start), nodes.get(&end)) else {
            continue;
        };
        let cited = [edge, *from, *to].map(|row| source(root, &manifest, row));
        let [Some(evidence), Some(left), Some(right)] = cited else {
            stale |= [edge, *from, *to].iter().zip(&cited).any(|(row, found)| {
                found.is_none()
                    && row["source_file"]
                        .as_str()
                        .is_some_and(|n| entry(root, &manifest, n).is_some())
            });
            continue;
        };
        let relation = edge["relation"].as_str()?;
        let symbol = |node: &Value, mut at: Value| {
            at["symbol"] = json!(
                node["label"]
                    .as_str()
                    .unwrap_or_default()
                    .chars()
                    .take(200)
                    .collect::<String>()
            );
            at
        };
        let score = |id: &str| scores.get(id).copied().unwrap_or_default();
        found.push((
            (
                score(&start).max(score(&end)),
                !matches!(relation, "contains" | "defines"),
            ),
            json!({"from": symbol(from, left), "relation": relation, "to": symbol(to, right),
                   "evidence": evidence,
                   "confidence": edge.get("confidence").cloned().unwrap_or_else(|| json!("unknown"))}),
        ));
    }
    found.sort_by_key(|row| std::cmp::Reverse(row.0));
    report["status"] = json!(if stale {
        "partially-stale"
    } else {
        "available"
    });
    report["relationships"] = json!(found.into_iter().take(8).map(|f| f.1).collect::<Vec<_>>());
    Some(report)
}

const RELEASES: &str = ".local/lib/autorouter/releases";

/// Source roots of the graphs: configured, else what each graph already records, else the
/// installed sources. A release directory recorded earlier is superseded by the current one,
/// and a project whose sources are gone is left out instead of failing the refresh.
pub(crate) fn projects(
    state: &Path,
    config: &Value,
    release: &Path,
    home: &Path,
) -> Vec<(&'static str, PathBuf, PathBuf)> {
    ["autorouter", "native"]
        .into_iter()
        .filter_map(|name| {
            let directory = state.join("graphs").join(name);
            let configured = config["graphs"][name].as_str().map(PathBuf::from);
            let recorded = fs::read_to_string(directory.join(".graphify_root"))
                .ok()
                .map(|text| PathBuf::from(text.trim()))
                .filter(|path| path.is_dir() && !path.starts_with(home.join(RELEASES)));
            let root = configured
                .or(recorded)
                .or_else(|| (name == "autorouter").then(|| release.to_owned()))?;
            let root = root.canonicalize().ok().filter(|path| path.is_dir())?;
            Some((name, root, directory))
        })
        .collect()
}

pub(crate) fn status(root: &Path, directory: &Path) -> Value {
    health(root, directory)
}

fn mark(path: &Path, when: SystemTime) -> Result<()> {
    File::create(path)?.set_modified(when)?;
    Ok(())
}

/// True when no source file or directory is newer than the marker. Directory times catch deletions.
fn unchanged_since(root: &Path, marker: &Path) -> bool {
    let Ok(since) = fs::metadata(marker).and_then(|m| m.modified()) else {
        return false;
    };
    let mut pending = vec![root.to_owned()];
    while let Some(directory) = pending.pop() {
        let newer = |path: &Path| {
            fs::symlink_metadata(path)
                .and_then(|m| m.modified())
                .map_or(true, |time| time >= since)
        };
        let Ok(entries) = fs::read_dir(&directory) else {
            return false;
        };
        if newer(&directory) {
            return false;
        }
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') || matches!(&*name, "target" | "node_modules" | "__pycache__")
            {
                continue;
            }
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(entry.path()),
                Ok(kind) if kind.is_file() && newer(&entry.path()) => return false,
                Ok(_) => (),
                Err(_) => return false,
            }
        }
    }
    true
}

fn graphify(root: &Path, output: &Path, force: bool) -> Result<()> {
    let mut command = Command::new("graphify");
    command
        .arg("update")
        .arg(root)
        .arg("--no-cluster")
        .current_dir(root)
        .envs([
            ("GRAPHIFY_BACKEND", "none"),
            ("GRAPHIFY_QUERY_LOG_DISABLE", "1"),
            ("GRAPHIFY_NO_TIPS", "1"),
            ("GRAPHIFY_FOLLOW_SYMLINKS", "0"),
            ("GRAPHIFY_MAX_WORKERS", "2"),
            ("PYTHONUNBUFFERED", "1"),
        ])
        .env("GRAPHIFY_OUT", output);
    if force {
        command.arg("--force");
    }
    let mut child = command.spawn()?;
    let deadline = Instant::now() + Duration::from_secs(900);
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(format!("graphify exited with {status}").into())
            };
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Err("graphify exceeded its time limit".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub(crate) fn refresh(root: &Path, directory: &Path, force: bool) -> Result<()> {
    let parent = directory.parent().ok_or("Graph directory has no parent")?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    let name = directory.file_name().ok_or("Graph directory has no name")?;
    let name = name.to_string_lossy();
    let lock = File::options()
        .create(true)
        .append(true)
        .open(parent.join(format!("{name}.lock")))?;
    lock.lock()?;
    let available = health(root, directory)["status"] == "available";
    let checked = directory.join(".autorouter_checked");
    // graphify rehashes every source to find nothing changed; a stat walk settles that cheaply.
    if available && !force && unchanged_since(root, &checked) {
        return Ok(());
    }
    let started = SystemTime::now();
    if available || !directory.join("graph.json").exists() {
        graphify(root, directory, force)?;
        return mark(&checked, started);
    }
    // graphify reads an old graph.json even with --force, so rebuild in an empty directory.
    let stage = tempfile::Builder::new()
        .prefix(&format!("{name}-repair-"))
        .tempdir_in(parent)?;
    let candidate = stage.path().join("graph");
    graphify(root, &candidate, force)?;
    identity(&candidate)?;
    let kind = if health(root, directory)["status"] == "wrong-root" {
        "previous"
    } else {
        "corrupt"
    };
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let previous = directory.with_file_name(format!("{name}.{kind}-{stamp}"));
    fs::rename(directory, &previous)?;
    if let Err(error) = fs::rename(&candidate, directory) {
        fs::rename(&previous, directory)?;
        return Err(error.into());
    }
    mark(&checked, started)?;
    if kind == "previous" {
        // A superseded release snapshot is rebuildable; keep only the newest one.
        let prefix = format!("{name}.previous-");
        for entry in fs::read_dir(parent)?.flatten() {
            if entry.file_name().to_string_lossy().starts_with(&prefix) && entry.path() != previous
            {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_is_skipped_only_while_sources_are_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("src");
        fs::create_dir_all(root.join("a/target")).unwrap();
        fs::write(root.join("a/one.rs"), "1").unwrap();
        let marker = dir.path().join("marker");
        assert!(!unchanged_since(&root, &marker), "never checked");
        let later = || SystemTime::now() + Duration::from_secs(1);
        mark(&marker, later()).unwrap();
        assert!(unchanged_since(&root, &marker));
        let touch = |path: &Path| {
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(later() + Duration::from_secs(5))
                .unwrap()
        };
        fs::write(root.join("a/target/ignored"), "build output").unwrap();
        touch(&root.join("a/target/ignored"));
        assert!(unchanged_since(&root, &marker));
        touch(&root.join("a/one.rs"));
        assert!(!unchanged_since(&root, &marker));
    }

    #[test]
    fn graph_roots_never_depend_on_a_sibling_of_the_release() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let release = home.join(RELEASES).join("fusion-new");
        let old = home.join(RELEASES).join("fusion-old");
        let checkout = home.join("checkout");
        for path in [&release, &old, &checkout] {
            fs::create_dir_all(path).unwrap();
        }
        let state = home.join("state");
        let roots = |config: Value| {
            projects(&state, &config, &release, &home)
                .into_iter()
                .map(|(name, root, _)| (name, root))
                .collect::<Vec<_>>()
        };
        assert_eq!(roots(json!({})), [("autorouter", release.clone())]);
        for (name, recorded) in [("autorouter", &old), ("native", &checkout)] {
            let graph = state.join("graphs").join(name);
            fs::create_dir_all(&graph).unwrap();
            fs::write(graph.join(".graphify_root"), recorded.to_str().unwrap()).unwrap();
        }
        assert_eq!(
            roots(json!({})),
            [
                ("autorouter", release.clone()),
                ("native", checkout.clone())
            ]
        );
        let configured = json!({"graphs": {"autorouter": checkout, "native": home.join("gone")}});
        assert_eq!(roots(configured), [("autorouter", checkout.clone())]);
    }
}
