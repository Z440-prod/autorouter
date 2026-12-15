//! Canonical Markdown with a rebuildable, credential-filtered FTS5 index.
//! Schema, freshness stamps and filtering match `src/autorouter/memory.py`, so both can share a database.
use crate::Result;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// Byte for byte the Python pattern: its hash names the index generation.
const SECRET: &str = r"-----BEGIN .*PRIVATE KEY-----|\bsk-[A-Za-z0-9_-]{16,}|\bgh[pousr]_[A-Za-z0-9]{30,}|\bgithub_pat_[A-Za-z0-9_]{30,}|\b(?:AKIA|ASIA)[A-Z0-9]{16}\b|\beyJ[A-Za-z0-9_-]{12,}\.[A-Za-z0-9_-]{12,}\.[A-Za-z0-9_-]{16,}|^\s*(?:api[_-]?key|access[_-]?token|password|secret)\s*[:=]";
const SNAPSHOT_SECONDS: f64 = 2.0;
const WATCHER_TTL: f64 = 45.0;
const EXCLUDED: [&str; 4] = ["cache", "node_modules", "credentials", "secrets"];
const BLOCKED: [&str; 3] = ["passwords", "id_rsa", "id_ed25519"];
const MAX_NOTE: u64 = 2_000_000;

pub struct Memory {
    pub root: PathBuf,
    db: Connection,
    scope: String,
    secret: Regex,
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

fn stamp(meta: &fs::Metadata) -> String {
    let nanos = |s: i64, n: i64| i128::from(s) * 1_000_000_000 + i128::from(n);
    format!(
        "[{}, {}, {}, {}, {}]",
        meta.dev(),
        meta.ino(),
        meta.size(),
        nanos(meta.mtime(), meta.mtime_nsec()),
        nanos(meta.ctime(), meta.ctime_nsec())
    )
}

fn excluded(name: &str) -> bool {
    name.starts_with('.') || EXCLUDED.contains(&name.to_lowercase().as_str())
}

fn eligible(relative: &Path) -> bool {
    let mut parts = Vec::new();
    for part in relative.components() {
        let Component::Normal(part) = part else {
            return false;
        };
        parts.push(part.to_string_lossy());
    }
    let Some(name) = parts.pop() else {
        return false;
    };
    let path = Path::new(name.as_ref());
    path.extension().is_some_and(|e| e == "md")
        && !name.starts_with('.')
        && !parts.iter().any(|part| excluded(part))
        && path.file_stem().is_some_and(|stem| {
            let stem = stem.to_string_lossy().to_lowercase();
            !BLOCKED.contains(&stem.as_str()) && !EXCLUDED.contains(&stem.as_str())
        })
}

/// Markdown files below `directory`, never following a symlinked directory.
fn walk(root: &Path, directory: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if !excluded(&entry.file_name().to_string_lossy()) {
                walk(root, &entry.path(), out);
            }
        } else if let Ok(relative) = entry.path().strip_prefix(root) {
            out.push(relative.to_owned());
        }
    }
}

/// The stored metadata with its header parsed again from the text. An older binary sharing this
/// index stores headers its own way, and the header decides project scope.
fn current_header(metadata: &str, body: &str) -> String {
    let mut meta: Value = serde_json::from_str(metadata).unwrap_or_else(|_| json!({}));
    meta["frontmatter"] = frontmatter(body).into();
    meta.to_string()
}

/// The block between a leading `---` line and the next `---` or `...` line.
fn frontmatter(body: &str) -> &str {
    let Some((first, rest)) = body.trim_start_matches('\u{feff}').split_once('\n') else {
        return "";
    };
    if first.trim_end() != "---" {
        return "";
    }
    let mut end = 0;
    for line in rest.split_inclusive('\n') {
        if matches!(line.trim_end(), "---" | "...") {
            return &rest[..end];
        }
        end += line.len();
    }
    ""
}

impl Memory {
    pub fn open(vault: &Path, database: &Path) -> Result<Self> {
        fs::create_dir_all(vault)?;
        let root = vault.canonicalize()?;
        let db = Connection::open(database)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
        db.execute_batch(
            "PRAGMA secure_delete=ON;
             CREATE TABLE IF NOT EXISTS vectors(path TEXT PRIMARY KEY, hash TEXT, provider TEXT, vector TEXT);
             CREATE TABLE IF NOT EXISTS notes(path TEXT PRIMARY KEY,hash TEXT,body TEXT,metadata TEXT);
             CREATE VIRTUAL TABLE IF NOT EXISTS search USING fts5(path,body);
             CREATE TABLE IF NOT EXISTS links(source TEXT,target TEXT,PRIMARY KEY(source,target));
             CREATE TABLE IF NOT EXISTS note_versions(path TEXT PRIMARY KEY, version TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS note_snapshot(id INTEGER PRIMARY KEY, scope TEXT NOT NULL, updated REAL NOT NULL);
             CREATE TABLE IF NOT EXISTS note_watcher(scope TEXT PRIMARY KEY, updated REAL NOT NULL);",
        )?;
        let scope = format!("{}:{:x}", root.display(), Sha256::digest(SECRET.as_bytes()));
        Ok(Self {
            root,
            db,
            scope,
            secret: Regex::new(&format!("(?mi){SECRET}"))?,
        })
    }

    fn exists(&self, sql: &str, values: impl rusqlite::Params) -> Result<bool> {
        Ok(self
            .db
            .query_row(sql, values, |_| Ok(()))
            .optional()?
            .is_some())
    }

    pub fn ensure_current(&mut self) -> Result<()> {
        let fresh =
            "SELECT 1 FROM note_snapshot WHERE id=1 AND scope=? AND updated BETWEEN ? AND ?";
        let time = now();
        if self.exists(fresh, params![self.scope, time - SNAPSHOT_SECONDS, time])? {
            return Ok(());
        }
        let available = self.exists("SELECT 1 FROM note_snapshot WHERE scope=?", [&self.scope])?;
        if available {
            if self.exists(
                "SELECT 1 FROM note_watcher WHERE scope=? AND updated BETWEEN ? AND ?",
                params![self.scope, time - WATCHER_TTL, time],
            )? {
                return Ok(());
            }
            self.db.busy_timeout(Duration::ZERO)?;
        }
        let result = self.reindex().map(drop);
        self.db.busy_timeout(Duration::from_secs(5))?;
        match result {
            // Another indexer holds the lock; its committed snapshot still answers.
            Err(error) if available && error.to_string().contains("locked") => Ok(()),
            other => other,
        }
    }

    /// Every directory an indexer may read.
    pub fn directories(&self) -> Vec<PathBuf> {
        let mut found = vec![self.root.clone()];
        let mut index = 0;
        while index < found.len() {
            for entry in fs::read_dir(&found[index]).into_iter().flatten().flatten() {
                if entry.file_type().is_ok_and(|kind| kind.is_dir())
                    && !excluded(&entry.file_name().to_string_lossy())
                {
                    found.push(entry.path());
                }
            }
            index += 1;
        }
        found
    }

    /// Tells readers that a watcher is keeping the snapshot current.
    pub fn heartbeat(&self) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO note_watcher VALUES(?,?)",
            params![self.scope, now()],
        )?;
        Ok(())
    }

    /// Returns the notes indexed and how many of them changed.
    pub fn reindex(&mut self) -> Result<(usize, usize)> {
        let mut updated = 0;
        let mut candidates = Vec::new();
        walk(&self.root, &self.root, &mut candidates);
        let tags = Regex::new(r"(?:^|[^\w])#([\w/-]+)")?;
        let links = Regex::new(r"\[\[([^\]]+)\]\]")?;
        // Immediate: a second indexer must see the committed snapshot before computing deletions.
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let same_scope = tx
            .query_row(
                "SELECT 1 FROM note_snapshot WHERE scope=?",
                [&self.scope],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        let previous: HashMap<String, (String, Option<String>)> = tx
            .prepare(
                "SELECT n.path,n.hash,v.version FROM notes n LEFT JOIN note_versions v USING(path)",
            )?
            .query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))?
            .collect::<rusqlite::Result<_>>()?;
        let mut seen = HashSet::new();
        for relative in candidates.iter().filter(|path| eligible(path)) {
            let file = self.root.join(relative);
            let Some(path) = relative.to_str() else {
                continue;
            };
            let Ok(before) = fs::symlink_metadata(&file) else {
                continue;
            };
            if !before.is_file() || before.len() > MAX_NOTE {
                continue;
            }
            let version = stamp(&before);
            let old = previous.get(path);
            if same_scope && old.is_some_and(|(_, v)| v.as_deref() == Some(version.as_str())) {
                seen.insert(path.to_owned());
                continue;
            }
            if file.canonicalize().ok().as_ref() != Some(&file) {
                continue;
            }
            let Ok(bytes) = fs::read(&file) else {
                continue;
            };
            let unchanged = fs::symlink_metadata(&file).is_ok_and(|m| stamp(&m) == version)
                && file.canonicalize().ok().as_ref() == Some(&file);
            if !unchanged {
                continue;
            }
            let body = String::from_utf8_lossy(&bytes)
                .replace("\r\n", "\n")
                .replace('\r', "\n");
            if self.secret.is_match(&body) {
                continue;
            }
            seen.insert(path.to_owned());
            let hash = format!("{:x}", Sha256::digest(body.as_bytes()));
            tx.execute(
                "INSERT OR REPLACE INTO note_versions VALUES(?,?)",
                [path, &version],
            )?;
            if old.is_some_and(|(h, _)| *h == hash) {
                continue;
            }
            let frontmatter = frontmatter(&body);
            let found: Vec<_> = tags.captures_iter(&body).map(|c| c[1].to_owned()).collect();
            let meta = json!({"tags": found, "frontmatter": frontmatter}).to_string();
            tx.execute(
                "INSERT OR REPLACE INTO notes VALUES(?,?,?,?)",
                [path, &hash, &body, &meta],
            )?;
            updated += 1;
            tx.execute("DELETE FROM search WHERE path=?", [path])?;
            tx.execute("INSERT INTO search VALUES(?,?)", [path, &body])?;
            tx.execute("DELETE FROM links WHERE source=?", [path])?;
            for target in links.captures_iter(&body) {
                let target = target[1].split('|').next().unwrap_or_default().to_owned();
                tx.execute("INSERT OR IGNORE INTO links VALUES(?,?)", [path, &target])?;
            }
        }
        for path in previous.keys().filter(|path| !seen.contains(*path)) {
            for (table, column) in [
                ("notes", "path"),
                ("search", "path"),
                ("links", "source"),
                ("note_versions", "path"),
                ("vectors", "path"),
            ] {
                tx.execute(&format!("DELETE FROM {table} WHERE {column}=?"), [path])?;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO note_snapshot VALUES(1,?,?)",
            params![self.scope, now()],
        )?;
        tx.commit()?;
        Ok((seen.len(), updated))
    }

    /// The stored content hash and metadata of one indexed note.
    pub fn note(&self, path: &str) -> Result<Option<(String, String)>> {
        let row: Option<(String, String, String)> = self
            .db
            .query_row(
                "SELECT hash,metadata,body FROM notes WHERE path=?",
                [path],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(row.map(|(hash, metadata, body)| (hash, current_header(&metadata, &body))))
    }

    /// The stored text of one indexed note.
    pub fn body(&self, path: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT body FROM notes WHERE path=?", [path], |r| r.get(0))
            .optional()?)
    }

    /// The metadata of every note that says it replaces another.
    pub fn superseding(&self) -> Result<Vec<String>> {
        Ok(self
            .db
            .prepare("SELECT metadata,body FROM notes WHERE body LIKE '%supersedes:%'")?
            .query_map([], |r| {
                Ok(current_header(
                    &r.get::<_, String>(0)?,
                    &r.get::<_, String>(1)?,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn search(&self, query: &str, limit: usize, folder: &str) -> Result<Vec<Value>> {
        let mut prefix = String::new();
        if !folder.is_empty() {
            for part in Path::new(folder).components() {
                match part {
                    Component::Normal(part) => {
                        prefix.push_str(&part.to_string_lossy());
                        prefix.push('/');
                    }
                    Component::CurDir => (),
                    _ => return Err("Folder must be relative to the vault".into()),
                }
            }
        }
        // Snippets and their file receipts come from one committed generation.
        let tx = self.db.unchecked_transaction()?;
        if !self.exists("SELECT 1 FROM note_snapshot WHERE scope=?", [&self.scope])? {
            return Ok(Vec::new());
        }
        let words = Regex::new(r"[\w./-]+")?;
        let tokens: Vec<&str> = words
            .find_iter(query)
            .map(|m| m.as_str())
            .take(32)
            .collect();
        if tokens.is_empty() {
            return Ok(Vec::new());
        }
        let expression = tokens
            .iter()
            .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" OR ");
        let mut rows: Vec<(String, String, f64)> = tx
            .prepare(
                "SELECT path,snippet(search,1,'','','…',40),bm25(search,8,1) AS rank
                 FROM search WHERE search MATCH ?1 AND substr(path,1,length(?2)) = ?2
                 ORDER BY rank,path LIMIT ?3",
            )?
            .query_map(params![expression, prefix, limit as i64], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let named = |path: &str| {
            let path = path.to_lowercase();
            tokens.iter().any(|t| path.contains(&t.to_lowercase()))
        };
        // Exact identifiers and paths rank ahead of broad lexical matches.
        // Equal scores order by path, not by the order the folder happened to be read in.
        rows.sort_by(|a, b| {
            (!named(&a.0))
                .cmp(&!named(&b.0))
                .then(a.2.total_cmp(&b.2))
                .then_with(|| a.0.cmp(&b.0))
        });
        let mut found = Vec::new();
        for (path, excerpt, rank) in rows {
            let version: Option<String> = tx
                .query_row(
                    "SELECT version FROM note_versions WHERE path=?",
                    [&path],
                    |row| row.get(0),
                )
                .optional()?;
            let file = self.root.join(&path);
            let fresh = fs::symlink_metadata(&file).is_ok_and(|m| {
                m.is_file()
                    && version.as_deref() == Some(stamp(&m).as_str())
                    && file
                        .canonicalize()
                        .is_ok_and(|real| real.starts_with(&self.root))
            });
            if fresh {
                found.push(json!({"path": path, "excerpt": excerpt, "rank": rank}));
            }
        }
        Ok(found)
    }

    pub fn status(&self) -> Result<Value> {
        let notes: i64 = self
            .db
            .query_row("SELECT count(*) FROM notes", [], |r| r.get(0))?;
        let integrity: String = self.db.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
        Ok(
            json!({"vault": self.root, "notes": notes, "integrity": integrity,
                  "semantic": "disabled; no embedding provider authorized"}),
        )
    }
}
