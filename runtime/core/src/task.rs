//! Fusion task state, its durable store and resource accounting.
//!
//! The database is shared with the Python orchestrator. Fields that drive decisions are typed;
//! every other key is carried through `rest` unchanged.

use crate::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeSet,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub const ORCHESTRATION: i64 = 2;
pub const POLICY_VERSION: i64 = 2;

macro_rules! states {
    ($name:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(from = "String", into = "String")]
        pub enum $name {
            $($variant,)+
            /// Written by another version. Preserved, never acted on.
            Other(String),
        }
        impl $name {
            pub fn as_str(&self) -> &str {
                match self { $(Self::$variant => $text,)+ Self::Other(text) => text }
            }
        }
        impl From<String> for $name {
            fn from(text: String) -> Self {
                match text.as_str() { $($text => Self::$variant,)+ _ => Self::Other(text) }
            }
        }
        impl From<$name> for String {
            fn from(state: $name) -> Self { state.as_str().to_owned() }
        }
    };
}

states!(TaskStatus {
    New => "new", Running => "running", Planned => "planned", Paused => "paused",
    Failed => "failed", Verified => "verified", Reported => "reported",
    Superseded => "superseded",
});
states!(NodeStatus {
    Pending => "pending", Running => "running", Received => "received",
    Blocked => "blocked", Done => "done",
});
states!(AttemptStatus {
    Active => "active", Received => "received", Accepted => "accepted",
    Blocked => "blocked", Failed => "failed", Cancelled => "cancelled", Lost => "lost",
});

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Attempt {
    pub provider: String,
    pub role: String,
    pub status: AttemptStatus,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

impl Attempt {
    fn count(&self, field: &str) -> Option<u64> {
        self.rest.get("usage")?.get(field)?.as_u64()
    }

    fn number(&self, field: &str) -> u64 {
        self.rest.get(field).and_then(Value::as_u64).unwrap_or(0)
    }

    fn flag(&self, field: &str) -> Option<bool> {
        self.rest.get(field).and_then(Value::as_bool)
    }

    /// Reported tokens, or the conservative reservation for a call that reported none.
    pub fn accounted(&self) -> u64 {
        match (self.count("input"), self.count("output")) {
            (Some(input), Some(output)) => input + output,
            _ if self.flag("dispatched") != Some(false) => self.number("reserved_tokens"),
            _ => 0,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Node {
    pub status: NodeStatus,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub status: TaskStatus,
    #[serde(default)]
    pub attempts: Vec<Attempt>,
    /// In creation order, which is the scheduling order.
    #[serde(default)]
    pub nodes: Map<String, Value>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

/// Provider usage over some attempts. Unreported values stay null, never zero.
pub fn totals<'a>(attempts: impl Iterator<Item = &'a Attempt> + Clone) -> Value {
    let sum = |field: &str| {
        let values: Vec<u64> = attempts.clone().filter_map(|a| a.count(field)).collect();
        (!values.is_empty()).then(|| values.iter().sum::<u64>())
    };
    let count = |test: &dyn Fn(&Attempt) -> bool| attempts.clone().filter(|a| test(a)).count();
    let (input, output, cached) = (sum("input"), sum("output"), sum("cached"));
    let elapsed: Vec<f64> = attempts
        .clone()
        .filter_map(|a| a.rest.get("seconds")?.as_f64())
        .collect();
    // Decimal formatting rounds the exact binary value, as Python's round() does.
    let seconds = (!elapsed.is_empty())
        .then(|| {
            format!("{:.3}", elapsed.iter().sum::<f64>())
                .parse::<f64>()
                .ok()
        })
        .flatten()
        .map_or_else(|| json!(0), |total| json!(total));
    json!({
        "calls": count(&|a| a.flag("dispatched") == Some(true)),
        "reservations": count(&|_| true),
        "failed": count(&|a| matches!(
            a.status, AttemptStatus::Failed | AttemptStatus::Cancelled | AttemptStatus::Lost)),
        "rate_limited": count(&|a| a.flag("limited") == Some(true)),
        "seconds": seconds,
        "reported_tokens": {
            "input": input, "output": output, "cached": cached,
            // Cached input is a subset of input; both parts stay visible.
            "uncached": input.zip(cached).map(|(i, c)| i as i64 - c as i64),
        },
        "calls_with_token_usage":
            count(&|a| a.count("input").is_some() && a.count("output").is_some()),
        "paid_cost": null,
    })
}

impl Task {
    fn text(&self, field: &str) -> &str {
        self.rest.get(field).and_then(Value::as_str).unwrap_or("")
    }

    fn limit(&self, field: &str) -> Option<f64> {
        self.rest.get("limits")?.get(field)?.as_f64()
    }

    /// Frontier tokens spent; local inference is reported but not budgeted.
    pub fn accounted_tokens(&self) -> u64 {
        self.attempts
            .iter()
            .filter(|a| a.provider != "local")
            .map(Attempt::accounted)
            .sum()
    }

    /// None for a current checkpoint, otherwise why not and whether it can be migrated.
    fn compatibility(&self) -> Option<(String, bool)> {
        if self.rest.get("orchestration").and_then(Value::as_i64) == Some(ORCHESTRATION)
            || matches!(
                self.status,
                TaskStatus::Verified | TaskStatus::Reported | TaskStatus::Superseded
            )
        {
            return None;
        }
        let empty = |field: &str| match self.rest.get(field) {
            None | Some(Value::Null) => true,
            Some(Value::Array(items)) => items.is_empty(),
            Some(_) => false,
        };
        let obsolete = if self.text("strategy") == "single"
            && empty("files")
            && empty("graph")
            && !self.rest.contains_key("agent_allowed")
        {
            Some("its one-shot strategy sends no repository context")
        } else if self.text("strategy") == "agentic" && prohibits_changes(self.text("objective")) {
            Some(
                "it planned an implementation phase for an objective that prohibits source changes",
            )
        } else {
            None
        };
        let harness = match self.text("harness") {
            "" => "unknown",
            version => version,
        };
        let mut reason = format!("created by AutoRouter {harness} with older orchestration");
        if let Some(why) = obsolete {
            reason = format!("{reason}; {why}");
        }
        Some((reason, obsolete.is_none()))
    }

    /// The next actions that can actually succeed for a stopped task.
    pub fn recovery(&self) -> Vec<String> {
        let task = &self.id;
        if self.status == TaskStatus::Superseded {
            let by = self
                .rest
                .get("superseded_by")
                .and_then(Value::as_str)
                .unwrap_or("None");
            return vec![format!("Restarted as {by}")];
        }
        if !matches!(self.status, TaskStatus::Paused | TaskStatus::Failed) {
            return Vec::new();
        }
        let restart = format!("/restart {task}");
        if let Some((_, migrate)) = self.compatibility() {
            let mut steps = vec![restart];
            if migrate {
                steps.push(format!("/migrate {task}"));
            }
            return steps;
        }
        let error = self.text("error").to_lowercase();
        let resume = format!("/resume {task}");
        let tokens = self.limit("tokens").unwrap_or(0.0) as u64;
        if error.contains("context budget") {
            let context = self.limit("context_bytes").unwrap_or(0.0) as u64;
            return vec![format!("/limits context={}", context * 2), resume];
        }
        if error.contains("budget") {
            let wall = self.rest.get("wall_seconds").and_then(Value::as_f64);
            if self.attempts.len() as f64 >= self.limit("calls").unwrap_or(99.0)
                || wall.unwrap_or(0.0) >= self.limit("seconds").unwrap_or(f64::INFINITY)
            {
                // Call and time limits have no terminal setting; a fresh task is the way out.
                return vec![
                    restart,
                    format!(
                        "CLI: autorouter run --resume {task} --retry-incomplete --max-calls 16 \
                         --max-seconds 7200"
                    ),
                ];
            }
            let used = self.accounted_tokens();
            let doubled = if used * 2 > tokens {
                tokens * 2
            } else {
                tokens
            };
            return vec![
                format!("/limits tokens={}", doubled.max(used + 50_000)),
                resume,
                restart,
            ];
        }
        if error.contains("missing toolchain") || error.contains("missing dependencies") {
            return vec!["/toolchain suggested".into(), resume];
        }
        if error.contains("claude") {
            return vec![
                "In the repository run `claude`, then /fusion-task".into(),
                resume,
            ];
        }
        if error.contains("head changed") {
            return vec![restart];
        }
        vec![resume, restart]
    }

    /// Why each provider did or did not do work on this task.
    fn contributions(&self, claude_available: bool) -> Value {
        let mut result = Map::new();
        for name in ["openai", "anthropic", "local"] {
            let mine: Vec<&Attempt> = self
                .attempts
                .iter()
                .filter(|a| {
                    a.provider == name || (name == "anthropic" && a.provider == "anthropic-native")
                })
                .collect();
            let note = if !mine.is_empty() {
                let roles: BTreeSet<&str> = mine.iter().map(|a| a.role.as_str()).collect();
                let roles: Vec<&str> = roles.into_iter().collect();
                format!("{} call(s): {}", mine.len(), roles.join(", "))
            } else if name == "openai" {
                if self.text("strategy") == "diagnostic" {
                    "not called: deterministic diagnostic".into()
                } else {
                    "not called".into()
                }
            } else if name == "anthropic" {
                let native: Vec<String> = self
                    .nodes
                    .iter()
                    .filter(|(_, n)| n["kind"] == "claude")
                    .map(|(k, n)| {
                        let status = n["status"].as_str().unwrap_or("");
                        format!("{k} {status} (native session)")
                    })
                    .collect();
                if !native.is_empty() {
                    native.join(", ")
                } else if !claude_available {
                    "idle: Claude Code is not installed".into()
                } else {
                    "idle: no Claude subtask requested (/agentic claude ROLE)".into()
                }
            } else {
                let present = |v: Option<&Value>| {
                    v.and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                };
                present(self.rest.get("local_note"))
                    .or_else(|| {
                        present(
                            self.rest
                                .get("task_profile")
                                .and_then(|p| p.pointer("/assist/classify")),
                        )
                    })
                    .unwrap_or_else(|| "idle: no running local model was used".into())
            };
            result.insert(name.into(), note.into());
        }
        result.into()
    }

    /// What `status TASK` shows: the state plus derived accounting and next steps.
    pub fn report(&self, claude_available: bool) -> Result<Value> {
        let mut report = serde_json::to_value(self)?;
        let map = report
            .as_object_mut()
            .ok_or("Task state is not an object")?;
        map.shift_remove("knowledge");
        map.shift_remove("graph");
        map.insert("recovery".into(), json!(self.recovery()));
        map.insert("contributions".into(), self.contributions(claude_available));
        let mut usage = Map::new();
        for attempt in &self.attempts {
            let provider = &attempt.provider;
            usage.entry(provider.clone()).or_insert_with(|| {
                totals(self.attempts.iter().filter(|a| &a.provider == provider))
            });
        }
        map.insert("usage".into(), usage.into());
        map.insert("usage_total".into(), totals(self.attempts.iter()));
        let coordination: u64 = self
            .attempts
            .iter()
            .map(|a| a.number("handoff_bytes"))
            .filter(|&bytes| bytes > 2)
            .sum();
        map.insert("coordination_bytes".into(), coordination.into());
        Ok(report)
    }
}

fn prohibits_changes(objective: &str) -> bool {
    static PATTERN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        // The Python pattern ends in a lookahead; here the terminator is consumed instead.
        regex::Regex::new(concat!(
            r"(?i)\b(?:do not|don't|never|must not|without)\s+(?:modify|modifying|change|changing|",
            r"edit|editing|alter|altering|touch|touching|write|writing)\s+(?:to\s+)?",
            r"(?:any\s+|the\s+|existing\s+)?(?:source(?:\s+code|\s+files)?|code(?:base)?|files|",
            r"repository|anything)\s*(?:[.;,!\n)]|$|\band\b|\bor\b)",
            r"|\bread[- ]only (?:task|diagnostic|investigation|analysis|run|mode)\b",
            r"|\bno (?:source|code) changes\b"
        ))
        .expect("valid pattern")
    });
    PATTERN.is_match(objective)
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS tasks(id TEXT PRIMARY KEY,state TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS events(seq INTEGER PRIMARY KEY,task TEXT,time REAL,kind TEXT,data TEXT);
CREATE INDEX IF NOT EXISTS events_by_task_kind ON events(task,kind,seq);
CREATE TABLE IF NOT EXISTS fusion_outcomes(
    policy INTEGER, harness TEXT, category TEXT, difficulty TEXT, strategy TEXT,
    task TEXT, generation INTEGER, transport TEXT, provider TEXT, model TEXT,
    effort TEXT, role TEXT, recorded REAL, data TEXT,
    PRIMARY KEY(task, generation));
CREATE INDEX IF NOT EXISTS fusion_route_outcomes
ON fusion_outcomes(policy,harness,category,difficulty,strategy,transport,provider,role,recorded);
";

/// How many assignments of a provider wait unclaimed in another workspace's store, read only.
pub fn waiting(database: &Path, provider: &str) -> Result<i64> {
    let db = Connection::open_with_flags(database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    Ok(db.query_row(
        "SELECT count(*) FROM fusion_assignments WHERE provider=?1 AND status='awaiting-user'",
        [provider],
        |r| r.get(0),
    )?)
}

/// One workspace's `tasks.sqlite`.
pub struct Store(Connection);

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "FULL")?;
        db.execute_batch(SCHEMA)?;
        Ok(Self(db))
    }

    pub fn get(&self, id: &str) -> Result<Task> {
        let state: Option<String> = self
            .0
            .query_row("SELECT state FROM tasks WHERE id=?", [id], |r| r.get(0))
            .optional()?;
        Ok(serde_json::from_str(&state.ok_or("Unknown task")?)?)
    }

    /// A checkpoint kept for another host: any JSON object with an `id`, in the same journal.
    pub fn snapshot(&self, id: &str) -> Result<Value> {
        let state: Option<String> = self
            .0
            .query_row("SELECT state FROM tasks WHERE id=?", [id], |r| r.get(0))
            .optional()?;
        Ok(serde_json::from_str(&state.ok_or("Unknown task")?)?)
    }

    pub fn save_snapshot(
        &mut self,
        id: &str,
        state: &Value,
        kind: &str,
        data: &Value,
    ) -> Result<()> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs_f64();
        let transaction = self.0.transaction()?;
        transaction.execute(
            "INSERT OR REPLACE INTO tasks VALUES(?,?)",
            (id, state.to_string()),
        )?;
        transaction.execute(
            "INSERT INTO events(task,time,kind,data) VALUES(?,?,?,?)",
            (id, now, kind, data.to_string()),
        )?;
        Ok(transaction.commit()?)
    }

    /// Newest first.
    pub fn recent(&self, limit: u32) -> Result<Vec<Task>> {
        let mut statement = self
            .0
            .prepare("SELECT state FROM tasks ORDER BY rowid DESC LIMIT ?")?;
        let states = statement.query_map([limit], |r| r.get::<_, String>(0))?;
        states
            .map(|state| Ok(serde_json::from_str(&state?)?))
            .collect()
    }

    /// Nodes handed to a user-run native session: no automatic provider may also execute them.
    pub fn native_reserved(&self, task: &str) -> Result<Vec<String>> {
        let known: bool = self.0.query_row(
            "SELECT count(*) > 0 FROM sqlite_master WHERE name='fusion_assignments'",
            [],
            |r| r.get(0),
        )?;
        if !known {
            return Ok(Vec::new());
        }
        let mut statement = self.0.prepare(
            "SELECT node FROM fusion_assignments WHERE task=? AND status IN \
             ('awaiting-user','claimed')",
        )?;
        let rows = statement.query_map([task], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// The newest journal entries of a task, oldest first: (sequence, time, kind).
    pub fn events(&self, task: &str, limit: u32) -> Result<Vec<(i64, f64, String)>> {
        let mut statement = self
            .0
            .prepare("SELECT seq,time,kind FROM events WHERE task=?1 ORDER BY seq DESC LIMIT ?2")?;
        let rows = statement.query_map((task, limit), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let mut events = rows.collect::<std::result::Result<Vec<_>, _>>()?;
        events.reverse();
        Ok(events)
    }

    /// Subtasks reserved for claiming sessions, newest first.
    pub fn assignments(&self, task: Option<&str>) -> Result<Vec<Value>> {
        let known: bool = self.0.query_row(
            "SELECT count(*) > 0 FROM sqlite_master WHERE name='fusion_assignments'",
            [],
            |r| r.get(0),
        )?;
        if !known {
            return Ok(Vec::new());
        }
        let mut statement = self.0.prepare(
            "SELECT task,node,provider,status,session,created,updated,note FROM fusion_assignments \
             WHERE ?1 IS NULL OR task=?1 ORDER BY created DESC LIMIT 100",
        )?;
        let rows = statement.query_map([task], |r| {
            Ok(
                serde_json::json!({"task": r.get::<_, String>(0)?, "node": r.get::<_, String>(1)?,
                "provider": r.get::<_, String>(2)?, "status": r.get::<_, String>(3)?,
                "session": r.get::<_, Option<String>>(4)?, "created": r.get::<_, f64>(5)?,
                "updated": r.get::<_, f64>(6)?, "note": r.get::<_, Option<String>>(7)?}),
            )
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Creates the tables that claiming sessions use, as the Python server does.
    pub fn ensure_assignments(&self) -> Result<()> {
        self.0.execute_batch(
            "CREATE TABLE IF NOT EXISTS fusion_assignments(
                task TEXT, node TEXT, provider TEXT, status TEXT, token_hash TEXT, session TEXT,
                created REAL, updated REAL, note TEXT, PRIMARY KEY(task, node));
            CREATE TABLE IF NOT EXISTS fusion_findings(
                id INTEGER PRIMARY KEY, task TEXT, node TEXT, provider TEXT, kind TEXT, body TEXT,
                created REAL);
            CREATE TABLE IF NOT EXISTS fusion_handoff_bytes(
                task TEXT, node TEXT, kind TEXT, bytes INTEGER, created REAL);",
        )?;
        Ok(())
    }

    /// Claims an assignment that is still waiting; the token is kept only as its hash.
    pub fn claim(
        &self,
        task: &str,
        node: &str,
        provider: &str,
        session: &str,
        hash: &str,
        now: f64,
    ) -> Result<bool> {
        let changed = self.0.execute(
            "UPDATE fusion_assignments SET status='claimed', token_hash=?1, session=?2, updated=?3 \
             WHERE task=?4 AND node=?5 AND provider=?6 AND status='awaiting-user'",
            (hash, session, now, task, node, provider),
        )?;
        Ok(changed == 1)
    }

    /// Whether this token hash holds the claim.
    pub fn claimed(&self, task: &str, node: &str, provider: &str, hash: &str) -> Result<bool> {
        Ok(self.0.query_row(
            "SELECT count(*) > 0 FROM fusion_assignments WHERE task=?1 AND node=?2 AND provider=?3 \
             AND status='claimed' AND token_hash=?4",
            (task, node, provider, hash),
            |r| r.get(0),
        )?)
    }

    /// Moves an assignment on; any status but claimed voids its token.
    pub fn release(
        &self,
        task: &str,
        node: &str,
        status: &str,
        note: Option<&str>,
        now: f64,
    ) -> Result<()> {
        self.0.execute(
            "UPDATE fusion_assignments SET status=?1, note=?2, updated=?3, token_hash=CASE WHEN \
             ?1='claimed' THEN token_hash ELSE NULL END WHERE task=?4 AND node=?5",
            (status, note, now, task, node),
        )?;
        Ok(())
    }

    pub fn finding(
        &self,
        task: &str,
        node: &str,
        provider: &str,
        kind: &str,
        body: &str,
        now: f64,
    ) -> Result<()> {
        self.0.execute(
            "INSERT INTO fusion_findings(task,node,provider,kind,body,created) VALUES(?1,?2,?3,?4,?5,?6)",
            (task, node, provider, kind, body, now),
        )?;
        Ok(())
    }

    pub fn handoff_bytes(
        &self,
        task: &str,
        node: &str,
        kind: &str,
        bytes: usize,
        now: f64,
    ) -> Result<()> {
        self.0.execute(
            "INSERT INTO fusion_handoff_bytes(task,node,kind,bytes,created) VALUES(?1,?2,?3,?4,?5)",
            (task, node, kind, bytes as i64, now),
        )?;
        Ok(())
    }

    /// Reserves a subtask for a session that claims it itself, through `fusion-mcp`.
    pub fn assign(&self, task: &str, node: &str, provider: &str, now: f64) -> Result<()> {
        self.0.execute_batch(
            "CREATE TABLE IF NOT EXISTS fusion_assignments(
                task TEXT, node TEXT, provider TEXT, status TEXT, token_hash TEXT, session TEXT,
                created REAL, updated REAL, note TEXT, PRIMARY KEY(task, node));
            CREATE TABLE IF NOT EXISTS fusion_findings(
                id INTEGER PRIMARY KEY, task TEXT, node TEXT, provider TEXT, kind TEXT, body TEXT,
                created REAL);
            CREATE TABLE IF NOT EXISTS fusion_handoff_bytes(
                task TEXT, node TEXT, kind TEXT, bytes INTEGER, created REAL);",
        )?;
        let claimed: bool = self.0.query_row(
            "SELECT count(*) > 0 FROM fusion_assignments WHERE task=? AND node=? AND status='claimed'",
            [task, node],
            |r| r.get(0),
        )?;
        if claimed {
            return Err("Already claimed by a native session".into());
        }
        self.0.execute(
            "INSERT OR REPLACE INTO fusion_assignments VALUES(?1,?2,?3,'awaiting-user',NULL,NULL,?4,?4,NULL)",
            (task, node, provider, now),
        )?;
        Ok(())
    }

    /// Recorded attempts for one kind of work in the last 90 days, newest first.
    pub fn route_history(&self, task: &Task, provider: &str, role: &str) -> Result<Vec<Value>> {
        let profile = task.rest.get("task_profile").cloned().unwrap_or_default();
        let labels: Vec<&str> = profile["labels"]
            .as_array()
            .map(|l| l.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let transport = match provider {
            "openai" => task.text("transport"),
            "mock" => "fixture",
            _ => "http",
        };
        let mut statement = self.0.prepare(
            "SELECT data FROM fusion_outcomes WHERE policy=? AND harness=? AND category=? \
             AND difficulty=? AND strategy=? AND transport=? AND provider=? AND role=? \
             AND recorded >= strftime('%s','now','-90 days') + 0 ORDER BY recorded DESC LIMIT 40",
        )?;
        let rows = statement.query_map(
            params![
                POLICY_VERSION,
                task.text("harness"),
                labels.join(","),
                profile["difficulty"].as_str(),
                task.text("strategy"),
                transport,
                provider,
                role
            ],
            |r| r.get::<_, String>(0),
        )?;
        rows.map(|row| Ok(serde_json::from_str(&row?)?)).collect()
    }

    /// Snapshot, journal entry and, for a finished task, route outcomes in one transaction.
    pub fn save(&mut self, task: &Task, kind: &str, data: &Value) -> Result<()> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64();
        let tx = self.0.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO tasks VALUES(?,?)",
            params![task.id, serde_json::to_string(task)?],
        )?;
        tx.execute(
            "INSERT INTO events(task,time,kind,data) VALUES(?,?,?,?)",
            params![task.id, now, kind, serde_json::to_string(data)?],
        )?;
        let current = task.rest.get("policy_version").and_then(Value::as_i64);
        if kind == "finished" && current == Some(POLICY_VERSION) {
            record_outcomes(&tx, task)?;
        }
        Ok(tx.commit()?)
    }
}

fn record_outcomes(db: &Connection, task: &Task) -> Result<()> {
    let empty = Value::Null;
    let profile = task.rest.get("task_profile").unwrap_or(&empty);
    let labels: Vec<&str> = profile["labels"]
        .as_array()
        .map(|l| l.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let review = task.rest.get("review").map(|r| r["status"].clone());
    let tracked = task.rest.get("route").map(|r| r["tracked_files"].clone());
    for attempt in &task.attempts {
        let mut data = serde_json::to_value(attempt)?;
        data["verdict"] = task.status.as_str().into();
        data["review"] = review.clone().unwrap_or(Value::Null);
        data["tracked_files"] = tracked.clone().unwrap_or(Value::Null);
        data["revision"] = task.rest.get("base").cloned().unwrap_or(Value::Null);
        db.execute(
            "INSERT OR REPLACE INTO fusion_outcomes VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![
                POLICY_VERSION,
                task.text("harness"),
                labels.join(","),
                profile["difficulty"].as_str(),
                task.text("strategy"),
                task.id,
                attempt.rest.get("generation").and_then(Value::as_i64),
                data["transport"].as_str().unwrap_or(task.text("transport")),
                attempt.provider,
                data["model"].as_str(),
                data["effort"].as_str(),
                attempt.role,
                task.rest.get("updated").and_then(Value::as_f64),
                serde_json::to_string(&data)?,
            ],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(value: Value) -> Task {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn unknown_keys_and_states_survive_a_round_trip() {
        let state = json!({"id": "a", "status": "hibernating", "new_field": {"x": [1.5, null]},
            "attempts": [{"provider": "p", "role": "r", "status": "parked", "effort": null}],
            "nodes": {"z": {"status": "done"}, "a": {"status": "pending"}}});
        let parsed = task(state.clone());
        assert_eq!(parsed.status, TaskStatus::Other("hibernating".into()));
        assert_eq!(serde_json::to_value(&parsed).unwrap(), state);
        let order: Vec<&String> = parsed.nodes.keys().collect();
        assert_eq!(order, ["z", "a"]);
    }

    #[test]
    fn unreported_usage_is_never_counted_as_zero() {
        let state = task(json!({"id": "a", "status": "paused", "attempts": [
            {"provider": "openai", "role": "r", "status": "lost", "reserved_tokens": 900},
            {"provider": "openai", "role": "r", "status": "failed", "reserved_tokens": 700,
             "dispatched": false},
            {"provider": "local", "role": "r", "status": "accepted",
             "usage": {"input": 5, "output": 1}}]}));
        assert_eq!(state.accounted_tokens(), 900);
        let openai = totals(state.attempts.iter().filter(|a| a.provider == "openai"));
        assert_eq!(openai["reported_tokens"]["input"], Value::Null);
        assert_eq!(openai["paid_cost"], Value::Null);
    }

    #[test]
    fn saving_records_outcomes_only_when_a_task_finishes() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::open(&directory.path().join("tasks.sqlite")).unwrap();
        let state = task(json!({"id": "a", "status": "verified", "policy_version": 2,
            "task_profile": {"labels": ["python"], "difficulty": "low"},
            "attempts": [{"provider": "mock", "role": "r", "status": "accepted", "generation": 1}]}));
        let outcomes = |store: &Store| {
            store
                .0
                .query_row("SELECT count(*) FROM fusion_outcomes", [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap()
        };
        store.save(&state, "started", &json!({})).unwrap();
        assert_eq!(outcomes(&store), 0);
        store.save(&state, "finished", &json!({})).unwrap();
        assert_eq!(outcomes(&store), 1);
        assert_eq!(store.get("a").unwrap().status, TaskStatus::Verified);
        assert!(store.get("b").is_err());
    }
}
