//! Application state, backend event handling and commands.
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEventKind};
use ratatui::text::Line;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use crate::backend::{Backend, Msg};
use crate::composer::Composer;
use crate::md;

pub const PROVIDERS: [&str; 3] = ["openai", "anthropic", "local"];
pub const MODES: [(&str, &str); 5] = [
    ("eco", "lowest verified computational expenditure"),
    ("auto", "task-dependent orchestration (default)"),
    ("turbo", "parallel independent execution"),
    ("deep", "strong reasoning, selective independent review"),
    ("manual", "explicit provider and model selection"),
];
pub const COMMANDS: [(&str, &str, &str); 38] = [
    ("/help", "", "Keyboard shortcuts and commands"),
    (
        "/model",
        "[name|auto]",
        "Choose the model for the lead provider",
    ),
    ("/effort", "[level|auto]", "Choose reasoning effort"),
    (
        "/mode",
        "[eco|auto|turbo|deep|manual]",
        "Choose execution mode",
    ),
    (
        "/provider",
        "[openai|anthropic|local|auto]",
        "Pin the lead provider (needed for manual)",
    ),
    ("/providers", "", "Provider connection management"),
    ("/agents", "", "Provider panels side by side"),
    ("/tasks", "", "Expanded task graph and live activity"),
    (
        "/memory",
        "[query]",
        "Search shared project memory (Obsidian)",
    ),
    (
        "/diff",
        "[task-id]",
        "Diff of the last verified branch, or working tree",
    ),
    (
        "/usage",
        "",
        "Reported token usage per provider and in total",
    ),
    (
        "/resume",
        "[task-id]",
        "Resume or inspect a previous session",
    ),
    (
        "/restart",
        "TASK",
        "Start a fresh task with a stopped task's objective",
    ),
    (
        "/migrate",
        "TASK",
        "Upgrade a compatible older checkpoint and resume it",
    ),
    (
        "/task",
        "[text]",
        "Schedule text as a task even if it reads like a question",
    ),
    (
        "/diagnose",
        "[auto|on|off]",
        "Read-only diagnostic with tools only (no frontier call)",
    ),
    (
        "/interrupt",
        "[node]",
        "Interrupt one worker (or all) without quitting",
    ),
    ("/files", "[path ...]", "Set the paths workers may edit"),
    (
        "/verify",
        "[command]",
        "Set the independent verification command",
    ),
    ("/plan", "", "Toggle plan-only (no execution)"),
    ("/collab", "", "Toggle collaboration between providers"),
    (
        "/local",
        "[start|stop|status|bench]",
        "Manage the local Qwen worker",
    ),
    (
        "/handoff",
        "[node]",
        "Assign a subtask to a native Claude Code session",
    ),
    (
        "/spec",
        "[path ...]",
        "Attach specification files to the objective (kept whole)",
    ),
    (
        "/limits",
        "[objective=N context=N tokens=N]",
        "Show or set size and budget limits",
    ),
    (
        "/fixture",
        "FIXTURE [GRAPH]",
        "Offline mock provider (no inference)",
    ),
    ("/clear", "", "Clear the conversation view"),
    ("/native", "", "Leave for the original native editor"),
    ("/classic", "", "Leave for the previous plain interface"),
    (
        "/workspace",
        "",
        "Repositories, revisions, uncommitted work, toolchains and commands",
    ),
    (
        "/repo",
        "NAME PATH | remove NAME",
        "Authorize or forget an additional repository",
    ),
    (
        "/toolchain",
        "[REPO] [SPEC ...]",
        "Read-only toolchain for commands (venv, rust:VERSION, directory, profile)",
    ),
    (
        "/check",
        "REPO COMMAND",
        "Add a repository acceptance command (REPO alone clears)",
    ),
    (
        "/dirty",
        "[ask|committed|snapshot]",
        "How uncommitted changes are treated",
    ),
    (
        "/budget",
        "[eco|auto|turbo|deep]",
        "Frontier token budget profile",
    ),
    (
        "/agentic",
        "[claude ROLE | local-first | off]",
        "Agentic controls: Claude subtasks, local-first",
    ),
    (
        "/publication",
        "[recover|rollback]",
        "Inspect or recover the last task's publication journal",
    ),
    ("/quit", "", "Exit"),
];

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    User,
    Assistant,
    Notice,
    Error,
    Tool,
}

pub struct Message {
    pub kind: Kind,
    pub title: String,
    pub text: String,
    pub expanded: bool,
    pub rev: usize,
    pub cache: Option<(usize, usize, Vec<Line<'static>>)>,
}

impl Message {
    pub fn new(kind: Kind, title: &str, text: &str) -> Self {
        Message {
            kind,
            title: title.into(),
            text: text.into(),
            expanded: kind != Kind::Tool,
            rev: 0,
            cache: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum PickAction {
    Model,
    Effort,
    Mode,
    Session,
    Interrupt,
    Providers,
    Palette,
}

pub struct PickItem {
    pub label: String,
    pub detail: String,
    pub value: String,
}

pub enum Overlay {
    None,
    Picker {
        title: String,
        items: Vec<PickItem>,
        sel: usize,
        action: PickAction,
        filter: String,
    },
    Help {
        scroll: usize,
    },
    Diff {
        title: String,
        lines: Vec<String>,
        scroll: usize,
    },
    Agents {
        focus: Option<usize>,
    },
    Tasks {
        scroll: usize,
    },
    Usage,
}

#[derive(Default, Clone)]
pub struct Settings {
    pub mode: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub files: Vec<String>,
    pub verify: Option<String>,
    pub plan_only: bool,
    pub collaborate: bool,
    pub memory: bool,
    pub mock: Option<String>,
    pub graph: Option<String>,
    pub specs: Vec<String>,
    pub max_objective: Option<u64>,
    pub context_bytes: Option<u64>,
    pub max_tokens: Option<u64>,
    pub budget: Option<String>,
    pub claude: Vec<String>,
    pub local_first: bool,
    pub diagnostic: Option<String>,
    /// One-shot flag for the next resume: "restart" or "migrate".
    pub resume_as: Option<&'static str>,
    /// One-shot: schedule the next prompt without the intent check (`/task`).
    pub as_task: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Pending {
    Hello,
    Run,
    Ask,
    History(bool),
    TaskDetail,
    Diff,
    Memory,
    Control,
    Local,
    Assign,
    Assignments,
    Workspace,
    Publication,
    Logs,
    Misc,
}

pub struct Provider {
    pub status: Value,
    pub probing: bool,
    pub integration: String,
}

pub struct App {
    pub be: Option<Backend>,
    pub composer: Composer,
    pub messages: Vec<Message>,
    pub scroll_back: usize,
    pub overlay: Overlay,
    pub settings: Settings,
    pub providers: HashMap<String, Provider>,
    pub local: Value,
    pub hello: Value,
    pub task: Option<Value>,
    pub running: bool,
    pub run_started: Option<Instant>,
    pub live_msg: Option<usize>,
    pub activity: VecDeque<(String, String)>,
    pub sidebar: bool,
    pub quit: bool,
    pub exec: Option<String>,
    pub pending: HashMap<u64, Pending>,
    pub history: Vec<Value>,
    pub assignments: Vec<Value>,
    pub last_task_id: Option<String>,
    pub ctrl_c: Option<Instant>,
    pub last_poll: Instant,
    pub slash_sel: usize,
    pub footer_note: Option<(Instant, String)>,
    pub limit_wait: Option<Instant>,
    pub last_prompt: Option<String>,
    /// Prompt waiting for the intent check, and the last one answered without a task.
    pub held: Option<String>,
    pub unscheduled: Option<String>,
    pub streams: HashMap<String, usize>,
}

fn ts() -> String {
    // wall-clock HH:MM:SS from the system clock without extra dependencies
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let local = unsafe_offset();
    let s = (secs as i64 + local) % 86400;
    format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}

fn unsafe_offset() -> i64 {
    // TZ offset via `date +%z` is avoided at runtime; honour AUTOROUTER_TZ_OFFSET_MIN, default UTC
    std::env::var("AUTOROUTER_TZ_OFFSET_MIN")
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0)
        * 60
}

pub fn fmt_dur(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 3600 {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        format!("{}s", s)
    }
}

pub fn workspace_report(data: &Value) -> String {
    let mut s = format!(
        "uncommitted changes: **{}**\n\n",
        data["dirty"].as_str().unwrap_or("ask")
    );
    let list = |v: &Value| {
        v.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str())
                    .collect::<Vec<_>>()
                    .join(" · ")
            })
            .unwrap_or_default()
    };
    for r in data["repositories"].as_array().cloned().unwrap_or_default() {
        s.push_str(&format!(
            "**{}** `{}` at `{}` · {} uncommitted\n",
            r["name"].as_str().unwrap_or("?"),
            r["path"].as_str().unwrap_or("?"),
            r["revision"].as_str().unwrap_or("?"),
            r["uncommitted"].as_u64().unwrap_or(0)
        ));
        for (label, key) in [
            ("toolchain", "toolchains"),
            ("checks", "verify"),
            ("suggested toolchain", "suggested_toolchains"),
        ] {
            let value = list(&r[key]);
            if !value.is_empty() {
                s.push_str(&format!("- {}: {}\n", label, value));
            }
        }
        if let Some(t) = r["tasks"].as_array() {
            if !t.is_empty() {
                s.push_str(&format!(
                    "- tasks: {}\n",
                    t.iter()
                        .map(|x| format!(
                            "{} {}",
                            short(&x["id"]),
                            x["status"].as_str().unwrap_or("")
                        ))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
        s.push('\n');
    }
    s.push_str("`/repo` `/toolchain` `/check` `/dirty` change this. Unregistered repositories are never read.");
    s
}

/// Budget, local-first status, pending Claude work and the next recovery step of a task snapshot.
pub fn agentic_report(t: &Value) -> String {
    let mut s = String::new();
    if let Some(limit) = t["budget"]["limit"].as_u64() {
        s.push_str(&format!(
            "**Budget** {} · {} of {} reported frontier tokens\n\n",
            t["budget"]["profile"].as_str().unwrap_or("?"),
            tokens(&t["budget"]["used"]),
            tokens(&json!(limit))
        ));
    }
    if let Some(r) = t["local_first"]["result"].as_str() {
        s.push_str(&format!(
            "**Local-first** {} {}\n\n",
            r,
            t["local_first"]["reason"].as_str().unwrap_or("")
        ));
    }
    if let Some(nodes) = t["nodes"].as_object() {
        for (name, n) in nodes {
            if name.starts_with("claude-") && n["status"] != "done" {
                s.push_str(&format!("**Claude assignment** `{}` is waiting. In your terminal:\n\n```\ncd {} && claude\n/fusion-task\n```\n\n", name, t["root"].as_str().unwrap_or(".")));
            }
        }
    }
    if let Some(u) = t["unpublished"].as_str() {
        s.push_str(&format!("{}\n\n", u));
    }
    if let Some(steps) = t["recovery"].as_array().filter(|a| !a.is_empty()) {
        s.push_str("**Recovery**\n\n");
        for step in steps {
            s.push_str(&format!("- `{}`\n", step.as_str().unwrap_or("")));
        }
        s.push('\n');
    }
    if matches!(
        t["status"].as_str(),
        Some("verified" | "reported" | "paused" | "failed")
    ) {
        if let Some(map) = t["contributions"].as_object() {
            s.push_str("**Providers**\n\n");
            for (name, why) in map {
                s.push_str(&format!("- {}: {}\n", name, why.as_str().unwrap_or("")));
            }
            s.push('\n');
        }
    }
    s
}

pub fn tokens(v: &Value) -> String {
    match v.as_u64() {
        Some(n) if n >= 10_000 => format!("{:.1}k", n as f64 / 1000.0),
        Some(n) => n.to_string(),
        None => "unknown".into(),
    }
}

impl App {
    pub fn new(be: Option<Backend>) -> Self {
        let mut providers = HashMap::new();
        for p in PROVIDERS {
            providers.insert(
                p.to_string(),
                Provider {
                    status: json!({"connection": "probing"}),
                    probing: true,
                    integration: String::new(),
                },
            );
        }
        let mut app = App {
            be,
            composer: Composer::default(),
            messages: vec![],
            scroll_back: 0,
            overlay: Overlay::None,
            settings: Settings {
                mode: "auto".into(),
                ..Default::default()
            },
            providers,
            local: Value::Null,
            hello: Value::Null,
            task: None,
            running: false,
            run_started: None,
            live_msg: None,
            activity: VecDeque::new(),
            sidebar: true,
            quit: false,
            exec: None,
            pending: HashMap::new(),
            history: vec![],
            assignments: vec![],
            last_task_id: None,
            ctrl_c: None,
            last_poll: Instant::now(),
            slash_sel: 0,
            footer_note: None,
            limit_wait: None,
            last_prompt: None,
            held: None,
            unscheduled: None,
            streams: HashMap::new(),
        };
        if app.be.is_some() {
            app.req("hello", json!({}), Pending::Hello);
        } else {
            app.notice(Kind::Error, "Backend unavailable", "The Fusion backend could not be started. Set AUTOROUTER_BACKEND or run `autorouter classic`.");
        }
        app
    }

    pub fn req(&mut self, op: &str, fields: Value, kind: Pending) -> u64 {
        if let Some(be) = self.be.as_mut() {
            let id = be.request(op, fields);
            self.pending.insert(id, kind);
            id
        } else {
            0
        }
    }

    pub fn notice(&mut self, kind: Kind, title: &str, text: &str) {
        self.messages.push(Message::new(kind, title, text));
        self.scroll_back = 0;
    }

    pub fn note(&mut self, text: &str) {
        self.footer_note = Some((Instant::now(), text.to_string()));
    }

    pub fn push_activity(&mut self, text: String) {
        self.activity.push_back((ts(), text));
        while self.activity.len() > 200 {
            self.activity.pop_front();
        }
    }

    // ------------------------------------------------------------------ backend messages
    pub async fn next_backend(&mut self) -> Msg {
        match &mut self.be {
            Some(backend) => backend
                .rx
                .recv()
                .await
                .unwrap_or_else(|| Msg::Closed("backend exited".into())),
            None => std::future::pending().await,
        }
    }

    pub fn backend_message(&mut self, message: Msg) {
        match message {
            Msg::Reply {
                id,
                ok,
                data,
                error,
            } => self.on_reply(id, ok, data, error),
            Msg::Event(event) => self.on_event(event),
            Msg::Closed(why) => {
                self.be = None;
                self.running = false;
                self.notice(Kind::Error, "Backend stopped", &why);
            }
        }
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        let footer = self
            .footer_note
            .as_ref()
            .map(|(time, _)| *time + Duration::from_secs(5));
        let assignments = (self.be.is_some()
            && self.assignments.iter().any(|a| a["status"] != "accepted"))
        .then(|| self.last_poll + Duration::from_secs(2));
        let limit = self
            .limit_wait
            .filter(|_| self.be.is_some())
            .map(|time| time + Duration::from_secs(60));
        [footer, assignments, limit].into_iter().flatten().min()
    }

    fn on_reply(&mut self, id: u64, ok: bool, data: Value, error: Option<String>) {
        let kind = self.pending.remove(&id).unwrap_or(Pending::Misc);
        if !ok {
            let e = error.unwrap_or_else(|| "request failed".into());
            if kind == Pending::Run || kind == Pending::Ask {
                if kind == Pending::Run {
                    self.running = false;
                }
                self.held = None;
                self.restore_draft();
            }
            if kind != Pending::Assignments {
                self.notice(Kind::Error, "Error", &e);
            }
            return;
        }
        match kind {
            Pending::Hello => {
                self.hello = data;
                self.req("providers", json!({}), Pending::Misc);
                self.req("local", json!({"action": "status"}), Pending::Local);
                self.req("assignments", json!({}), Pending::Assignments);
            }
            Pending::Local => {
                self.local = data.clone();
                if let Some(t) = data["note"].as_str() {
                    self.note(t);
                }
            }
            Pending::History(open) => {
                self.history = data.as_array().cloned().unwrap_or_default();
                if let Some(t) = self.history.first() {
                    self.last_task_id = t["id"].as_str().map(String::from);
                }
                if open {
                    self.open_sessions();
                }
            }
            Pending::TaskDetail => self.show_task_detail(data),
            Pending::Diff => {
                let text = data["text"].as_str().unwrap_or("").to_string();
                if text.is_empty() {
                    let note = data["note"].as_str().unwrap_or("No changes to show.");
                    self.notice(Kind::Notice, "Diff", note);
                } else {
                    let title = data["branch"]
                        .as_str()
                        .map(|b| format!("diff · {}", b))
                        .unwrap_or_else(|| "diff · working tree".into());
                    self.overlay = Overlay::Diff {
                        title,
                        lines: text.lines().map(String::from).collect(),
                        scroll: 0,
                    };
                }
            }
            Pending::Memory => {
                let mut out = String::new();
                if let Some(m) = data["matches"].as_array() {
                    if m.is_empty() {
                        out.push_str("No matching notes.");
                    }
                    for n in m {
                        out.push_str(&format!(
                            "**{}**\n\n> {}\n\n",
                            n["path"].as_str().unwrap_or("?"),
                            n["excerpt"].as_str().unwrap_or("").replace('\n', " ")
                        ));
                    }
                } else {
                    out = format!("Memory status: `{}`", data["status"]);
                }
                self.notice(
                    Kind::Assistant,
                    "Project memory (untrusted source data)",
                    &out,
                );
            }
            Pending::Control => {
                self.note(&format!("interrupt queued for {}", data["nodes"]));
            }
            Pending::Assign => {
                let text = format!(
                    "Subtask **{}** is now *awaiting a user-authorized Claude Code session*. Nothing runs automatically.\n\nIn your own Claude Code session, run `/fusion-task` (or `/fusion-status`) — the shared Fusion MCP server hands it this task, and `/fusion-submit` returns the result.",
                    data["node"].as_str().unwrap_or("?")
                );
                self.notice(Kind::Assistant, "Native Claude handoff", &text);
                self.req("assignments", json!({}), Pending::Assignments);
            }
            Pending::Assignments => {
                let old = self.assignments.len();
                let new: Vec<Value> = data.as_array().cloned().unwrap_or_default();
                for a in &new {
                    let prev = self
                        .assignments
                        .iter()
                        .find(|p| p["task"] == a["task"] && p["node"] == a["node"]);
                    if prev
                        .map(|p| p["status"] != a["status"])
                        .unwrap_or(old > 0 || a["status"] != "awaiting-user")
                    {
                        self.push_activity(format!(
                            "claude {}: {} → {}",
                            a["task"]
                                .as_str()
                                .unwrap_or("")
                                .chars()
                                .take(8)
                                .collect::<String>(),
                            a["node"].as_str().unwrap_or(""),
                            a["status"].as_str().unwrap_or("")
                        ));
                    }
                }
                self.assignments = new;
            }
            Pending::Workspace => {
                let text = workspace_report(&data);
                self.notice(Kind::Assistant, "Workspace", &text);
            }
            Pending::Publication => {
                let mut text = format!(
                    "status **{}**\n\n",
                    data["status"].as_str().unwrap_or("recovered")
                );
                for r in data["repos"].as_array().cloned().unwrap_or_default() {
                    text.push_str(&format!(
                        "- `{}` {}\n",
                        r["name"].as_str().unwrap_or("?"),
                        r["state"].as_str().unwrap_or("?")
                    ));
                }
                if data["status"] == "committing" || data["status"] == "needs-recovery" {
                    text.push_str("\n`/publication recover` finishes it; `/publication rollback` removes this task's branches.");
                }
                self.notice(Kind::Assistant, "Publication journal", &text);
            }
            Pending::Logs => {
                let verif = self
                    .task
                    .as_ref()
                    .and_then(|t| t["verification"].as_array().cloned())
                    .unwrap_or_default();
                for (i, l) in data
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .iter()
                    .enumerate()
                {
                    let (cmd, code) = verif
                        .get(i)
                        .map(|r| {
                            (
                                r["argv"]
                                    .as_array()
                                    .map(|a| {
                                        a.iter()
                                            .filter_map(|x| x.as_str())
                                            .collect::<Vec<_>>()
                                            .join(" ")
                                    })
                                    .unwrap_or_default(),
                                r["exit_code"].to_string(),
                            )
                        })
                        .unwrap_or_default();
                    let title =
                        format!("verification · $ {} · exit {} · Ctrl+O expands", cmd, code);
                    self.messages.push(Message::new(
                        Kind::Tool,
                        &title,
                        l["tail"].as_str().unwrap_or("").trim_end(),
                    ));
                }
            }
            Pending::Ask => self.on_ask(&data),
            Pending::Run | Pending::Misc => {}
        }
    }

    fn provider_event(&mut self, v: &Value) {
        if let Some(name) = v["name"].as_str() {
            let st = v["status"].clone();
            let probing = st["connection"] == "probing";
            let entry = self.providers.entry(name.to_string()).or_insert(Provider {
                status: json!({}),
                probing: true,
                integration: String::new(),
            });
            entry.status = st.clone();
            entry.probing = probing;
            entry.integration = v["integration"].as_str().unwrap_or("").to_string();
            if name == "openai"
                && !probing
                && self.limit_wait.is_some()
                && st["connection"] == "connected"
                && !is_limited(&st)
            {
                self.limit_wait = None;
                self.notice(Kind::Notice, "Codex allowance available", "The reported window is no longer exhausted. `/resume` continues the checkpointed task; nothing was resumed automatically.");
            }
        }
    }

    fn on_event(&mut self, v: Value) {
        match v["event"].as_str().unwrap_or("") {
            "provider" => self.provider_event(&v),
            "local" => {
                self.local = v["status"].clone();
                if let Some(e) = v["error"].as_str() {
                    self.notice(Kind::Error, "Local worker", e);
                }
            }
            "log" => {}
            "stream" => self.on_stream(v),
            "task" => self.on_task(v),
            "task-result" => self.on_result(v),
            _ => {}
        }
    }

    /// Genuine incremental provider output, kept apart from structured task events.
    fn on_stream(&mut self, v: Value) {
        let node = v["node"].as_str().unwrap_or("?").to_string();
        let kind = v["stream"].as_str().unwrap_or("");
        let key = format!("{}:{}", node, kind);
        let text = v["text"].as_str().unwrap_or("").to_string();
        match kind {
            "files" => {
                let paths: Vec<String> = v["paths"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                self.push_activity(format!("{}: files {}", node, paths.join(", ")));
            }
            "assistant-text" | "reasoning-summary" | "tool-output" => {
                let (mk, title) = match kind {
                    "assistant-text" => (Kind::Assistant, format!("{} · provider stream", node)),
                    "reasoning-summary" => (
                        Kind::Notice,
                        format!(
                            "Reasoning summary · {} (provider-supplied display text)",
                            node
                        ),
                    ),
                    _ => (Kind::Tool, format!("tool output · {}", node)),
                };
                match self.streams.get(&key).copied() {
                    Some(i) if i < self.messages.len() => {
                        let m = &mut self.messages[i];
                        if kind == "tool-output" {
                            m.text.push_str(&text);
                            if m.text.len() > 8000 {
                                let cut = m.text.len() - 8000;
                                m.text = m.text[cut..].to_string();
                            }
                        } else {
                            m.text = text;
                        }
                        m.rev += 1;
                    }
                    _ => {
                        let mut m = Message::new(mk, &title, &text);
                        if kind == "tool-output" {
                            m.expanded = false;
                        }
                        self.messages.push(m);
                        self.streams.insert(key, self.messages.len() - 1);
                    }
                }
                if self.scroll_back == 0 {
                    self.scroll_back = 0;
                }
            }
            _ => {}
        }
    }

    fn on_task(&mut self, v: Value) {
        let kind = v["kind"].as_str().unwrap_or("").to_string();
        let task = v["task"].clone();
        let d = v["details"].clone();
        if !self.running {
            self.running = true;
        }
        if self.run_started.is_none() {
            self.run_started = Some(Instant::now());
        }
        let node = d["node"].as_str().unwrap_or("").to_string();
        let line = match kind.as_str() {
            "created" => Some(format!("task {} created", short(&task["id"]))),
            "started" => Some("task started".to_string()),
            "plan-ready" => Some(format!(
                "plan ready · {} subtasks",
                task["nodes"].as_object().map(|n| n.len()).unwrap_or(0)
            )),
            "provider-reserved" => Some(format!(
                "{} reserved for {} · {} / {}",
                d["provider"].as_str().unwrap_or("?"),
                node,
                d["model"].as_str().unwrap_or("?"),
                d["effort"].as_str().unwrap_or("default")
            )),
            "worker-started" => Some(format!("{} started", node)),
            "provider-event" => match d["kind"].as_str() {
                Some("item/started") => Some(format!(
                    "{}: {} started",
                    node,
                    d["item"].as_str().unwrap_or("item")
                )),
                Some("item/completed") => Some(format!(
                    "{}: {} finished",
                    node,
                    d["item"].as_str().unwrap_or("item")
                )),
                Some("allowance") => Some("usage windows updated".into()),
                _ => None,
            },
            "handoff-received" => Some(format!("{} returned a result", node)),
            "worker-staged" => Some(format!("{} staged in isolated worktree", node)),
            "integration-started" => Some("integrating compatible changes".into()),
            "integration-staged" => Some("integration staged".into()),
            "verification-started" => Some("independent verification running".into()),
            "verification-finished" => Some("independent verification finished".into()),
            "branch-published" => Some(format!(
                "verified branch {}",
                d["branch"].as_str().unwrap_or("")
            )),
            "provider-failed" => Some(format!(
                "{} failed: {}",
                node,
                d["error"].as_str().unwrap_or("")
            )),
            "finished" => Some(format!(
                "finished · {}",
                task["status"].as_str().unwrap_or("")
            )),
            other => Some(other.replace('-', " ")),
        };
        if let Some(l) = line {
            self.push_activity(l);
        }
        if kind == "verification-finished" {
            if let Some(id) = task["id"].as_str() {
                self.req("logs", json!({"task": id}), Pending::Logs);
            }
        }
        self.last_task_id = task["id"].as_str().map(String::from);
        self.task = Some(task);
        self.refresh_live();
    }

    fn refresh_live(&mut self) {
        let Some(t) = self.task.clone() else { return };
        let mut s = String::new();
        let strat = t["strategy"].as_str().unwrap_or("?");
        let lead = t["lead"].as_str().unwrap_or("deterministic");
        s.push_str(&format!(
            "**Strategy** `{}` · lead `{}` · mode `{}`\n\n",
            strat,
            lead,
            t["mode"].as_str().unwrap_or("?")
        ));
        if let Some(r) = t["route"].as_object() {
            let why: Vec<String> = r
                .iter()
                .filter(|(k, _)| !matches!(k.as_str(), "providers" | "lead" | "tracked_files"))
                .map(|(k, v)| {
                    format!(
                        "{} {}",
                        k.replace('_', " "),
                        v.as_str()
                            .map(String::from)
                            .unwrap_or_else(|| v.to_string())
                    )
                })
                .collect();
            if !why.is_empty() {
                s.push_str(&format!("*Why:* {}\n\n", why.join(" · ")));
            }
        }
        if let Some(nodes) = t["nodes"].as_object() {
            for (name, n) in nodes {
                let st = n["status"].as_str().unwrap_or("?");
                let g = glyph(st);
                let sum = n["summary"].as_str().or(n["error"].as_str()).unwrap_or("");
                s.push_str(&format!(
                    "{} **{}** `{}` {} {}  \n",
                    g,
                    name,
                    n["provider"].as_str().unwrap_or("–"),
                    st,
                    sum
                ));
            }
            s.push('\n');
        }
        s.push_str(&agentic_report(&t));
        if let Some(v) = t["verification"].as_array() {
            for r in v {
                let ok = r["passed"].as_bool().unwrap_or(false);
                s.push_str(&format!(
                    "{} [{}] verification `{}` exit {}\n\n",
                    if ok { "✓" } else { "✕" },
                    r["repository"].as_str().unwrap_or("main"),
                    r["argv"]
                        .as_array()
                        .map(|a| a
                            .iter()
                            .filter_map(|x| x.as_str())
                            .collect::<Vec<_>>()
                            .join(" "))
                        .unwrap_or_default(),
                    r["exit_code"]
                ));
            }
        }
        if let Some(b) = t["branch"].as_str() {
            s.push_str(&format!(
                "Verified local branch `{}` — `/diff` to review.\n\n",
                b.trim_start_matches("refs/heads/")
            ));
        }
        if let Some(e) = t["error"].as_str() {
            s.push_str(&format!("**Stopped:** {}\n", e));
        }
        let title = format!(
            "Fusion {} · {}",
            short(&t["id"]),
            t["status"].as_str().unwrap_or("")
        );
        match self.live_msg {
            Some(i) if i < self.messages.len() => {
                self.messages[i].text = s;
                self.messages[i].title = title;
                self.messages[i].rev += 1;
            }
            _ => {
                let mut m = Message::new(Kind::Assistant, &title, &s);
                m.expanded = true;
                self.messages.push(m);
                self.live_msg = Some(self.messages.len() - 1);
            }
        }
    }

    fn on_result(&mut self, v: Value) {
        self.running = false;
        self.run_started = None;
        self.live_msg = None;
        if let Some(text) = v["reply"]["text"].as_str() {
            self.notice(
                Kind::Assistant,
                v["reply"]["title"].as_str().unwrap_or(""),
                text,
            );
        }
        if let Some(e) = v["error"].as_str() {
            let mut text = e.to_string();
            let low = e.to_lowercase();
            if e.contains("--dirty") {
                text.push_str(
                    "\n\n`/dirty snapshot` or `/dirty committed`, then send the objective again.",
                );
            }
            if v["limited"].as_bool().unwrap_or(false)
                || low.contains("rate limit")
                || low.contains("rate-limit")
                || low.contains("cooling")
            {
                text.push_str("\n\nThe provider reported a limit; AutoRouter will not bypass it. Task state is checkpointed.\n- Continue independent work with another provider: `/provider local`\n- Hand a subtask to your own Claude Code session: `/handoff NODE`\n- Resume when the allowance returns: `/resume`");
            } else if low.contains("no authorized") || low.contains("no authorized provider") {
                text.push_str("\n\nNo provider can execute automatically. Check `/providers`; Qwen can be started with `/local start`. For Claude Code use `/handoff`.");
            } else if self
                .task
                .as_ref()
                .map(|t| t["status"] == "paused")
                .unwrap_or(false)
            {
                text.push_str("\n\nThe task is paused and checkpointed — `/resume` continues it.");
            }
            if text.contains("limit") && v["limited"].as_bool().unwrap_or(false) {
                self.limit_wait = Some(Instant::now());
            }
            if self.task.is_none() {
                self.restore_draft();
                text.push_str("\n\nYour prompt was put back in the composer unchanged.");
            }
            self.notice(Kind::Error, "Task did not complete", &text);
        } else if let Some(b) = v["branch"].as_str() {
            self.note(&format!("verified branch {}", b));
        }
        self.req("history", json!({"limit": 30}), Pending::History(false));
    }

    // ------------------------------------------------------------------ actions
    pub fn submit(&mut self) {
        let text = self.composer.text();
        let t = text.trim().to_string();
        if t.is_empty() {
            return;
        }
        if t.starts_with('/') && !t.contains('\n') {
            self.composer.submit();
            self.command(&t);
            return;
        }
        let limit = self.settings.max_objective.unwrap_or_else(|| {
            self.hello["limits"]["objective"]
                .as_u64()
                .unwrap_or(262_144)
        }) as usize;
        if text.len() > limit {
            self.notice(Kind::Error, "Prompt too large", &format!("{} bytes exceeds the objective limit of {} bytes. Your draft is kept in the composer; nothing was truncated or sent. Raise it with `/limits objective=N` (hard cap {}) or attach the document with `/spec PATH`.", text.len(), limit, self.hello["limits"]["objective_hard"].as_u64().unwrap_or(1_048_576)));
            return;
        }
        self.composer.submit();
        self.last_prompt = Some(text.clone());
        // Ask what the message means first: questions are answered without scheduling anything.
        let mut req = json!({"prompt": t});
        if !self.settings.specs.is_empty() {
            req["spec_files"] = json!(self.settings.specs);
        }
        self.held = Some(t);
        self.req("ask", req, Pending::Ask);
    }

    fn on_ask(&mut self, data: &Value) {
        let Some(prompt) = self.held.take() else {
            return;
        };
        let reply = &data["reply"];
        if reply.is_object() {
            self.messages.push(Message::new(Kind::User, "you", &prompt));
            self.unscheduled = Some(prompt);
            self.last_prompt = None;
            let mut m = Message::new(
                Kind::Assistant,
                reply["title"].as_str().unwrap_or(""),
                reply["text"].as_str().unwrap_or(""),
            );
            m.expanded = true;
            self.messages.push(m);
            self.scroll_back = 0;
            self.live_msg = None;
        } else if self.running {
            self.note("a task is running — /interrupt it first");
            self.restore_draft();
        } else {
            self.start_run(&prompt, None);
        }
    }

    fn restore_draft(&mut self) {
        if let Some(p) = self.last_prompt.take() {
            if self.composer.is_empty() {
                self.composer.set(&p);
            }
        }
    }

    pub fn start_run(&mut self, prompt: &str, resume: Option<&str>) {
        if self.be.is_none() {
            return;
        }
        let s = self.settings.clone();
        if !prompt.is_empty() {
            self.messages.push(Message::new(Kind::User, "you", prompt));
        } else if let Some(r) = resume {
            self.messages
                .push(Message::new(Kind::User, "you", &format!("/resume {}", r)));
        }
        self.scroll_back = 0;
        let mut req = json!({"prompt": prompt, "mode": s.mode, "files": s.files, "memory": s.memory, "plan_only": s.plan_only, "collaborate": s.collaborate});
        if !s.specs.is_empty() {
            req["spec_files"] = json!(s.specs);
        }
        if let Some(v) = s.max_objective {
            req["max_objective"] = json!(v);
        }
        if let Some(v) = s.context_bytes {
            req["context_bytes"] = json!(v);
        }
        if let Some(v) = s.max_tokens {
            req["max_tokens"] = json!(v);
        }
        if let Some(p) = &s.provider {
            req["provider"] = json!(p);
        }
        if let Some(m) = &s.model {
            req["model"] = json!(m);
        }
        if let Some(e) = &s.effort {
            req["effort"] = json!(e);
        }
        if let Some(v) = &s.verify {
            req["verify"] = json!([v]);
        }
        if let Some(m) = &s.mock {
            req["mock"] = json!(m);
        }
        // The saved registration applies to every run; resumed tasks keep what they were created with.
        if resume.is_none() {
            req["workspace"] = json!(true);
        }
        if let Some(v) = &s.budget {
            req["budget"] = json!(v);
        }
        if !s.claude.is_empty() {
            req["claude"] = json!(s.claude);
        }
        if s.local_first {
            req["local_first"] = json!(true);
        }
        if let Some(d) = &s.diagnostic {
            req["diagnostic"] = json!(d);
        }
        if std::mem::take(&mut self.settings.as_task) {
            req["task"] = json!(true);
        }
        if let Some(flag) = self.settings.resume_as.take() {
            if resume.is_some() {
                req[flag] = json!(true);
            }
        }
        if let Some(g) = &s.graph {
            req["graph"] = json!(g);
        }
        if let Some(r) = resume {
            req["resume"] = json!(r);
            req["retry"] = json!(true);
        }
        self.running = true;
        self.run_started = Some(Instant::now());
        self.live_msg = None;
        self.activity.clear();
        self.streams.clear();
        self.task = None;
        self.req("run", req, Pending::Run);
    }

    pub fn interrupt(&mut self, node: Option<&str>) {
        let Some(id) = self.last_task_id.clone() else {
            return;
        };
        if !self.running {
            self.note("nothing is running");
            return;
        }
        let mut req = json!({"task": id, "operation": "cancel"});
        if let Some(n) = node {
            req["node"] = json!(n);
        }
        self.req("control", req, Pending::Control);
    }

    fn active_nodes(&self) -> Vec<(String, String)> {
        let mut v = vec![];
        if let Some(t) = &self.task {
            if let Some(a) = t["attempts"].as_array() {
                for at in a.iter().filter(|a| a["status"] == "active") {
                    v.push((
                        at["node"].as_str().unwrap_or("").to_string(),
                        at["provider"].as_str().unwrap_or("").to_string(),
                    ));
                }
            }
        }
        v
    }

    pub fn open_interrupt_picker(&mut self) {
        let act = self.active_nodes();
        if act.is_empty() {
            self.note("no active worker to interrupt");
            return;
        }
        let mut items: Vec<PickItem> = act
            .iter()
            .map(|(n, p)| PickItem {
                label: n.clone(),
                detail: format!("interrupt {} worker on {}", p, n),
                value: n.clone(),
            })
            .collect();
        items.push(PickItem {
            label: "all workers".into(),
            detail: "interrupt every active worker; the harness stays open".into(),
            value: "*".into(),
        });
        self.overlay = Overlay::Picker {
            title: "Interrupt".into(),
            items,
            sel: 0,
            action: PickAction::Interrupt,
            filter: String::new(),
        };
    }

    pub fn open_sessions(&mut self) {
        let items: Vec<PickItem> = self
            .history
            .iter()
            .map(|h| PickItem {
                label: format!(
                    "{} {:<9} {}",
                    short(&h["id"]),
                    h["status"].as_str().unwrap_or("?"),
                    h["strategy"].as_str().unwrap_or("")
                ),
                detail: h["objective"]
                    .as_str()
                    .unwrap_or("")
                    .replace('\n', " ")
                    .chars()
                    .take(80)
                    .collect(),
                value: h["id"].as_str().unwrap_or("").to_string(),
            })
            .collect();
        if items.is_empty() {
            self.notice(
                Kind::Notice,
                "Sessions",
                "No previous Fusion tasks in this repository.",
            );
            return;
        }
        self.overlay = Overlay::Picker {
            title: "Sessions — Enter resumes unfinished tasks, inspects finished ones".into(),
            items,
            sel: 0,
            action: PickAction::Session,
            filter: String::new(),
        };
    }

    fn show_task_detail(&mut self, data: Value) {
        let t = &data["task"];
        let mut s = format!(
            "**Objective:** {}\n\n**Status** `{}` · strategy `{}` · mode `{}`\n\n",
            t["objective"].as_str().unwrap_or(""),
            t["status"].as_str().unwrap_or(""),
            t["strategy"].as_str().unwrap_or(""),
            t["mode"].as_str().unwrap_or("")
        );
        if let Some(nodes) = t["nodes"].as_object() {
            for (n, v) in nodes {
                s.push_str(&format!(
                    "{} **{}** `{}` {} — {}  \n",
                    glyph(v["status"].as_str().unwrap_or("")),
                    n,
                    v["provider"].as_str().unwrap_or("–"),
                    v["status"].as_str().unwrap_or(""),
                    v["summary"].as_str().unwrap_or("")
                ));
            }
        }
        if let Some(e) = t["error"].as_str() {
            s.push_str(&format!("\n**Stopped:** {}\n", e));
        }
        self.last_task_id = t["id"].as_str().map(String::from);
        self.task = Some(t.clone());
        self.notice(Kind::Assistant, &format!("Session {}", short(&t["id"])), &s);
    }

    pub fn open_palette(&mut self) {
        let items = COMMANDS
            .iter()
            .map(|(c, a, d)| PickItem {
                label: format!("{} {}", c, a).trim().to_string(),
                detail: d.to_string(),
                value: c.to_string(),
            })
            .collect();
        self.overlay = Overlay::Picker {
            title: "Command palette".into(),
            items,
            sel: 0,
            action: PickAction::Palette,
            filter: String::new(),
        };
    }

    pub fn open_model_picker(&mut self) {
        let mut items = vec![PickItem {
            label: "auto".into(),
            detail: "router chooses per task and phase".into(),
            value: "".into(),
        }];
        for p in ["openai", "local"] {
            if let Some(ms) = self
                .providers
                .get(p)
                .and_then(|x| x.status["models"].as_array())
            {
                for m in ms {
                    let name = m["model"].as_str().unwrap_or("").to_string();
                    let effs = m["supportedReasoningEfforts"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|e| e["reasoningEffort"].as_str())
                                .collect::<Vec<_>>()
                                .join("/")
                        })
                        .unwrap_or_default();
                    items.push(PickItem {
                        label: name.clone(),
                        detail: format!(
                            "{}{}",
                            p,
                            if effs.is_empty() {
                                String::new()
                            } else {
                                format!(" · efforts {}", effs)
                            }
                        ),
                        value: name,
                    });
                }
            }
        }
        self.overlay = Overlay::Picker {
            title: "Model (applies to the lead provider)".into(),
            items,
            sel: 0,
            action: PickAction::Model,
            filter: String::new(),
        };
    }

    pub fn open_effort_picker(&mut self) {
        let mut items = vec![PickItem {
            label: "auto".into(),
            detail: "router chooses".into(),
            value: "".into(),
        }];
        for e in ["none", "minimal", "low", "medium", "high", "xhigh", "max"] {
            items.push(PickItem {
                label: e.into(),
                detail: "".into(),
                value: e.into(),
            });
        }
        self.overlay = Overlay::Picker {
            title: "Reasoning effort (must be advertised by the model)".into(),
            items,
            sel: 0,
            action: PickAction::Effort,
            filter: String::new(),
        };
    }

    pub fn open_mode_picker(&mut self) {
        let items = MODES
            .iter()
            .map(|(m, d)| PickItem {
                label: m.to_string(),
                detail: d.to_string(),
                value: m.to_string(),
            })
            .collect();
        let sel = MODES
            .iter()
            .position(|(m, _)| *m == self.settings.mode)
            .unwrap_or(1);
        self.overlay = Overlay::Picker {
            title: "Execution mode".into(),
            items,
            sel,
            action: PickAction::Mode,
            filter: String::new(),
        };
    }

    pub fn open_providers(&mut self) {
        let items = vec![
            PickItem {
                label: "re-check all providers".into(),
                detail: "probe Codex, Claude Code and Qwen again".into(),
                value: "probe".into(),
            },
            PickItem {
                label: "start local Qwen worker".into(),
                detail: "launch the configured llama.cpp server (loopback only)".into(),
                value: "local-start".into(),
            },
            PickItem {
                label: "stop local Qwen worker".into(),
                detail: "only stops a worker started by AutoRouter".into(),
                value: "local-stop".into(),
            },
            PickItem {
                label: "disconnect Qwen".into(),
                detail: "remove the local endpoint from routing".into(),
                value: "local-off".into(),
            },
            PickItem {
                label: "Codex sign-in help".into(),
                detail: "sign in with the official client: codex login".into(),
                value: "codex-help".into(),
            },
            PickItem {
                label: "Claude Code setup help".into(),
                detail: "native session + Fusion MCP (no tokens are shared)".into(),
                value: "claude-help".into(),
            },
        ];
        self.overlay = Overlay::Picker {
            title: "Provider connections".into(),
            items,
            sel: 0,
            action: PickAction::Providers,
            filter: String::new(),
        };
    }

    fn apply_pick(&mut self, action: PickAction, value: String) {
        match action {
            PickAction::Model => { self.settings.model = if value.is_empty() { None } else { Some(value) }; }
            PickAction::Effort => { self.settings.effort = if value.is_empty() { None } else { Some(value) }; }
            PickAction::Mode => { self.settings.mode = value; }
            PickAction::Session => {
                let h = self.history.iter().find(|h| h["id"] == value.as_str()).cloned();
                let status = h.as_ref().and_then(|h| h["status"].as_str()).unwrap_or("").to_string();
                if matches!(status.as_str(), "paused" | "failed" | "planned" | "running" | "new") && !self.running {
                    self.start_run("", Some(&value));
                } else {
                    self.req("task", json!({"task": value}), Pending::TaskDetail);
                }
            }
            PickAction::Interrupt => self.interrupt(if value == "*" { None } else { Some(&value) }),
            PickAction::Palette => {
                let (cmd, arg) = (value.as_str(), "");
                match cmd {
                    "/model" | "/effort" | "/mode" | "/providers" | "/agents" | "/tasks" | "/usage" | "/help" | "/resume" | "/diff" | "/local" | "/clear" | "/plan" | "/collab" | "/interrupt" | "/quit" => self.command(&format!("{} {}", cmd, arg)),
                    _ => self.composer.set(&format!("{} ", cmd)),
                }
            }
            PickAction::Providers => match value.as_str() {
                "probe" => { for p in self.providers.values_mut() { p.probing = true; } self.req("providers", json!({}), Pending::Misc); }
                "local-start" => { self.req("local", json!({"action": "start"}), Pending::Local); self.note("starting local Qwen worker…"); }
                "local-stop" => { self.req("local", json!({"action": "stop"}), Pending::Local); }
                "local-off" => { self.req("connect", json!({"provider": "local", "action": "disconnect"}), Pending::Misc); }
                "codex-help" => self.notice(Kind::Notice, "Codex sign-in", "Run `codex login` in another terminal (official client, ChatGPT login). AutoRouter never handles your tokens. Then choose *re-check all providers*."),
                _ => self.notice(Kind::Assistant, "Claude Code (native session)", "Register the Fusion MCP server and skills once: `autorouter claude install`. Then in your own Claude Code session use `/fusion-task`, `/fusion-review`, `/fusion-status`, `/fusion-submit`. AutoRouter does not use subscription credentials; automatic Claude runs need an API key plus `--allow-paid`."),
            },
        }
    }

    pub fn command(&mut self, line: &str) {
        let line = line.trim();
        let (cmd, arg) = line
            .split_once(' ')
            .map(|(a, b)| (a, b.trim()))
            .unwrap_or((line, ""));
        match cmd {
            "/help" | "/?" => self.overlay = Overlay::Help { scroll: 0 },
            "/quit" | "/exit" | "/q" => self.quit = true,
            "/clear" => {
                self.messages.clear();
                self.live_msg = None;
                self.streams.clear();
            }
            "/model" => {
                if arg.is_empty() {
                    self.open_model_picker()
                } else {
                    self.settings.model = if arg == "auto" {
                        None
                    } else {
                        Some(arg.into())
                    };
                }
            }
            "/effort" => {
                if arg.is_empty() {
                    self.open_effort_picker()
                } else if [
                    "auto", "none", "minimal", "low", "medium", "high", "xhigh", "max",
                ]
                .contains(&arg)
                {
                    self.settings.effort = if arg == "auto" {
                        None
                    } else {
                        Some(arg.into())
                    };
                } else {
                    self.notice(
                        Kind::Error,
                        "Effort",
                        "Use none, minimal, low, medium, high, xhigh, max or auto",
                    );
                }
            }
            "/mode" => {
                if arg.is_empty() {
                    self.open_mode_picker()
                } else if MODES.iter().any(|(m, _)| *m == arg) {
                    self.settings.mode = arg.into();
                } else {
                    self.notice(Kind::Error, "Mode", "Use eco, auto, turbo, deep or manual");
                }
            }
            "/provider" => {
                if arg == "auto" || arg.is_empty() {
                    self.settings.provider = None
                } else if ["openai", "anthropic", "local", "mock"].contains(&arg) {
                    self.settings.provider = Some(arg.into())
                } else {
                    self.notice(
                        Kind::Error,
                        "Provider",
                        "Use openai, anthropic, local, mock or auto",
                    )
                }
            }
            "/providers" => self.open_providers(),
            "/agents" => self.overlay = Overlay::Agents { focus: None },
            "/tasks" => self.overlay = Overlay::Tasks { scroll: 0 },
            "/usage" => self.overlay = Overlay::Usage,
            "/memory" => {
                self.req("memory", json!({"query": arg}), Pending::Memory);
            }
            "/diff" => {
                if let Some(id) = if arg.is_empty() {
                    self.last_task_id.clone()
                } else {
                    Some(arg.to_string())
                } {
                    let branch = self
                        .task
                        .as_ref()
                        .and_then(|t| t["branch"].as_str())
                        .is_some()
                        || !arg.is_empty();
                    if branch {
                        self.req("diff", json!({"task": id}), Pending::Diff);
                    } else {
                        self.req("working-diff", json!({}), Pending::Diff);
                    }
                } else {
                    self.req("working-diff", json!({}), Pending::Diff);
                }
            }
            "/resume" => {
                if arg.is_empty() {
                    self.req("history", json!({"limit": 30}), Pending::History(true));
                } else {
                    self.start_run("", Some(arg));
                }
            }
            "/restart" | "/migrate" => {
                if arg.is_empty() {
                    self.notice(Kind::Error, "Recovery", "Name the task: `/restart TASK` or `/migrate TASK` (see `/resume` for the list)");
                } else if self.running {
                    self.note("a task is running — /interrupt it first");
                } else {
                    self.settings.resume_as = Some(if cmd == "/restart" {
                        "restart"
                    } else {
                        "migrate"
                    });
                    self.start_run("", Some(arg));
                }
            }
            "/task" => {
                let text = if arg.is_empty() {
                    self.unscheduled.take()
                } else {
                    Some(arg.to_string())
                };
                match text {
                    _ if self.running => self.note("a task is running — /interrupt it first"),
                    Some(t) => {
                        self.settings.as_task = true;
                        self.last_prompt = Some(t.clone());
                        self.start_run(&t, None);
                    }
                    None => self.notice(Kind::Error, "Task", "Use `/task TEXT`"),
                }
            }
            "/diagnose" => {
                if ["auto", "on", "off", ""].contains(&arg) {
                    self.settings.diagnostic = match arg {
                        "on" | "off" => Some(arg.into()),
                        "auto" => None,
                        _ => self.settings.diagnostic.clone(),
                    };
                    self.note(&format!(
                        "read-only diagnostic: {}",
                        self.settings
                            .diagnostic
                            .clone()
                            .unwrap_or_else(|| "auto".into())
                    ));
                } else {
                    self.notice(Kind::Error, "Diagnose", "Use auto, on or off");
                }
            }
            "/interrupt" => {
                if arg.is_empty() {
                    if self.active_nodes().len() > 1 {
                        self.open_interrupt_picker()
                    } else {
                        self.interrupt(None)
                    }
                } else {
                    self.interrupt(Some(arg))
                }
            }
            "/files" => {
                self.settings.files = arg.split_whitespace().map(String::from).collect();
                self.note(&format!(
                    "workers may edit: {}",
                    if self.settings.files.is_empty() {
                        "nothing (read-only)".into()
                    } else {
                        self.settings.files.join(", ")
                    }
                ));
            }
            "/verify" => {
                self.settings.verify = if arg.is_empty() {
                    None
                } else {
                    Some(arg.into())
                };
            }
            "/plan" => {
                self.settings.plan_only = !self.settings.plan_only;
                self.note(&format!(
                    "plan-only {}",
                    if self.settings.plan_only { "on" } else { "off" }
                ));
            }
            "/collab" => {
                self.settings.collaborate = !self.settings.collaborate;
                self.note(&format!(
                    "collaboration {}",
                    if self.settings.collaborate {
                        "on"
                    } else {
                        "off"
                    }
                ));
            }
            "/memory-on" => {
                self.settings.memory = !self.settings.memory;
            }
            "/local" => {
                let a = if arg.is_empty() { "status" } else { arg };
                match a {
                    "start" | "stop" | "status" => { self.req("local", json!({"action": a}), Pending::Local); self.note(&format!("local {}…", a)); }
                    "bench" => self.notice(Kind::Notice, "Local benchmark", "Run `python3 -m autorouter.local_service` benchmark via `autorouter local bench` in a shell — it saturates the CPU for a few minutes, so it is not started from the UI."),
                    _ => self.notice(Kind::Error, "Local", "Use start, stop or status"),
                }
            }
            "/handoff" => {
                let node = if arg.is_empty() {
                    self.task
                        .as_ref()
                        .and_then(|t| t["nodes"].as_object())
                        .and_then(|n| {
                            n.iter()
                                .find(|(_, v)| v["status"] != "done")
                                .map(|(k, _)| k.clone())
                        })
                } else {
                    Some(arg.to_string())
                };
                match (self.last_task_id.clone(), node) {
                    (Some(id), Some(n)) => { self.req("assign", json!({"task": id, "node": n}), Pending::Assign); }
                    _ => self.notice(Kind::Error, "Handoff", "No unfinished subtask. Run a task with `/plan` first, then `/handoff NODE`."),
                }
            }
            "/spec" => {
                self.settings.specs = arg.split_whitespace().map(String::from).collect();
                self.note(&format!(
                    "specification files: {}",
                    if self.settings.specs.is_empty() {
                        "none".into()
                    } else {
                        self.settings.specs.join(", ")
                    }
                ));
            }
            "/limits" => {
                for kv in arg.split_whitespace() {
                    let Some((k, v)) = kv.split_once('=') else {
                        continue;
                    };
                    let Ok(n) = v.replace('_', "").parse::<u64>() else {
                        self.notice(
                            Kind::Error,
                            "Limits",
                            "Values are whole numbers of bytes/tokens",
                        );
                        continue;
                    };
                    match k {
                        "objective" => self.settings.max_objective = Some(n),
                        "context" => self.settings.context_bytes = Some(n),
                        "tokens" => self.settings.max_tokens = Some(n),
                        _ => self.notice(
                            Kind::Error,
                            "Limits",
                            "Use objective=, context= or tokens=",
                        ),
                    }
                }
                let l = &self.hello["limits"];
                let text = format!("objective **{}** bytes (hard cap {}) · context **{}** bytes (hard cap {}) · tokens **{}**\n\nThe backend rejects a prompt that does not fit these together; it never truncates.", self.settings.max_objective.unwrap_or(l["objective"].as_u64().unwrap_or(0)), l["objective_hard"], self.settings.context_bytes.unwrap_or(l["context_bytes"].as_u64().unwrap_or(0)), l["context_hard"], self.settings.max_tokens.unwrap_or(l["tokens"].as_u64().unwrap_or(0)));
                self.notice(Kind::Notice, "Limits", &text);
            }
            "/fixture" => {
                let parts: Vec<&str> = arg.split_whitespace().collect();
                if parts.is_empty() {
                    self.settings.mock = None;
                    self.settings.graph = None;
                    self.settings.provider = None;
                    self.note("offline fixture cleared");
                } else {
                    self.settings.mock = Some(parts[0].into());
                    self.settings.graph = parts.get(1).map(|s| s.to_string());
                    self.settings.provider = Some("mock".into());
                    self.note("offline mock provider selected — no inference");
                }
            }
            "/workspace" => {
                self.req("workspace", json!({}), Pending::Workspace);
            }
            "/repo" => {
                let parts: Vec<&str> = arg.split_whitespace().collect();
                match parts.as_slice() {
                    ["remove", name] => {
                        self.req(
                            "workspace",
                            json!({"action": "remove-repo", "name": name}),
                            Pending::Workspace,
                        );
                    }
                    [name, path @ ..] if !path.is_empty() => {
                        self.req(
                            "workspace",
                            json!({"action": "add-repo", "name": name, "values": [path.join(" ")]}),
                            Pending::Workspace,
                        );
                    }
                    _ => self.notice(
                        Kind::Error,
                        "Repository",
                        "Use /repo NAME PATH or /repo remove NAME",
                    ),
                }
            }
            "/toolchain" => {
                let mut parts: Vec<&str> = arg.split_whitespace().collect();
                if parts.is_empty() {
                    self.req("workspace", json!({}), Pending::Workspace);
                    return;
                }
                // A first word that is not a path, a profile list or rust is the repository name.
                let name = if parts.len() > 1
                    && !parts[0].contains('/')
                    && !parts[0].starts_with("rust")
                {
                    parts.remove(0)
                } else {
                    "main"
                };
                let values: Vec<&str> = if parts == ["clear"] { vec![] } else { parts };
                self.req(
                    "workspace",
                    json!({"action": "toolchain", "name": name, "values": values}),
                    Pending::Workspace,
                );
            }
            "/check" => {
                let (name, command) = arg.split_once(' ').unwrap_or((arg, ""));
                if name.is_empty() {
                    self.notice(
                        Kind::Error,
                        "Check",
                        "Use /check REPO COMMAND (REPO is main or a registered name)",
                    );
                    return;
                }
                let values: Vec<&str> = if command.trim().is_empty() {
                    vec![]
                } else {
                    vec![command.trim()]
                };
                self.req(
                    "workspace",
                    json!({"action": "verify", "name": name, "values": values}),
                    Pending::Workspace,
                );
            }
            "/dirty" => {
                if arg.is_empty() {
                    self.req("workspace", json!({}), Pending::Workspace);
                } else {
                    self.req(
                        "workspace",
                        json!({"action": "dirty", "values": [arg]}),
                        Pending::Workspace,
                    );
                }
            }
            "/budget" => {
                if ["eco", "auto", "turbo", "deep", "unrestricted"].contains(&arg) {
                    self.settings.budget = Some(arg.into());
                    self.settings.max_tokens = None;
                } else if arg == "default" {
                    self.settings.budget = None;
                } else if !arg.is_empty() {
                    self.notice(Kind::Error, "Budget", "Use eco, auto, turbo, deep, unrestricted or default; larger research budgets need /limits tokens=N");
                    return;
                }
                self.note(&format!("budget profile {} (eco 30k · auto 100k · turbo 200k · deep 300k reported frontier tokens · unrestricted: no AutoRouter caps, stops only when done, cancelled, stuck or provider-limited)", self.settings.budget.clone().unwrap_or_else(|| "follows mode".into())));
            }
            "/agentic" => {
                let parts: Vec<&str> = arg.split_whitespace().collect();
                match parts.as_slice() {
                    ["claude", role]
                        if [
                            "architecture",
                            "investigation",
                            "implementation",
                            "debugging",
                            "security-review",
                            "code-review",
                        ]
                        .contains(role) =>
                    {
                        if !self.settings.claude.iter().any(|r| r == role) {
                            self.settings.claude.push((*role).into());
                        }
                    }
                    ["local-first"] => self.settings.local_first = !self.settings.local_first,
                    ["off"] => {
                        self.settings.claude.clear();
                        self.settings.local_first = false;
                    }
                    [] => {}
                    _ => {
                        self.notice(Kind::Error, "Agentic", "Use claude ROLE (architecture, investigation, implementation, debugging, security-review, code-review), local-first or off");
                        return;
                    }
                }
                self.note(&format!(
                    "Claude subtasks: {} · local-first (experimental): {}",
                    if self.settings.claude.is_empty() {
                        "none".into()
                    } else {
                        self.settings.claude.join(", ")
                    },
                    if self.settings.local_first {
                        "on"
                    } else {
                        "off"
                    }
                ));
            }
            "/publication" => match self.last_task_id.clone() {
                Some(id) => {
                    let action = if arg.is_empty() { "show" } else { arg };
                    self.req(
                        "publication",
                        json!({"task": id, "action": action}),
                        Pending::Publication,
                    );
                }
                None => self.notice(Kind::Error, "Publication", "No task yet"),
            },
            "/native" => {
                self.exec = Some("native".into());
                self.quit = true;
            }
            "/classic" => {
                self.exec = Some("classic".into());
                self.quit = true;
            }
            _ => self.notice(
                Kind::Error,
                "Unknown command",
                &format!("`{}` — press F1 or Ctrl+P to list commands", cmd),
            ),
        }
    }

    // ------------------------------------------------------------------ keys
    pub fn slash_matches(&self) -> Vec<(&'static str, &'static str, &'static str)> {
        let t = self.composer.text();
        if !t.starts_with('/') || t.contains(' ') || t.contains('\n') {
            return vec![];
        }
        COMMANDS
            .iter()
            .filter(|(c, _, _)| c.starts_with(t.as_str()))
            .cloned()
            .collect()
    }

    pub fn on_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        // overlays capture input first
        match &mut self.overlay {
            Overlay::None => {}
            Overlay::Picker {
                items,
                sel,
                filter,
                action,
                ..
            } => {
                let visible: Vec<usize> = items
                    .iter()
                    .enumerate()
                    .filter(|(_, i)| {
                        filter.is_empty()
                            || i.label.to_lowercase().contains(&filter.to_lowercase())
                            || i.detail.to_lowercase().contains(&filter.to_lowercase())
                    })
                    .map(|(n, _)| n)
                    .collect();
                match k.code {
                    KeyCode::Esc => self.overlay = Overlay::None,
                    KeyCode::Up => *sel = sel.saturating_sub(1),
                    KeyCode::Down => *sel = (*sel + 1).min(visible.len().saturating_sub(1)),
                    KeyCode::Backspace => {
                        filter.pop();
                        *sel = 0;
                    }
                    KeyCode::Char(c) if !ctrl => {
                        filter.push(c);
                        *sel = 0;
                    }
                    KeyCode::Enter => {
                        let chosen = visible.get(*sel).map(|&n| items[n].value.clone());
                        let act = *action;
                        self.overlay = Overlay::None;
                        if let Some(v) = chosen {
                            self.apply_pick(act, v);
                        }
                    }
                    _ => {}
                }
                return;
            }
            Overlay::Help { scroll } => {
                match k.code {
                    KeyCode::Esc | KeyCode::Char('q') => self.overlay = Overlay::None,
                    KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => *scroll += 1,
                    KeyCode::PageUp => *scroll = scroll.saturating_sub(10),
                    KeyCode::PageDown | KeyCode::Char(' ') => *scroll += 10,
                    KeyCode::Home => *scroll = 0,
                    KeyCode::End => *scroll = usize::MAX / 2,
                    _ => {}
                }
                return;
            }
            Overlay::Usage => {
                if matches!(k.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q')) {
                    self.overlay = Overlay::None;
                }
                return;
            }
            Overlay::Diff { scroll, lines, .. } => {
                match k.code {
                    KeyCode::Esc | KeyCode::Char('q') => self.overlay = Overlay::None,
                    KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => {
                        *scroll = (*scroll + 1).min(lines.len().saturating_sub(1))
                    }
                    KeyCode::PageUp => *scroll = scroll.saturating_sub(20),
                    KeyCode::PageDown | KeyCode::Char(' ') => {
                        *scroll = (*scroll + 20).min(lines.len().saturating_sub(1))
                    }
                    KeyCode::Home | KeyCode::Char('g') => *scroll = 0,
                    KeyCode::End | KeyCode::Char('G') => *scroll = lines.len().saturating_sub(1),
                    KeyCode::Char('n') => {
                        if let Some(p) = lines
                            .iter()
                            .skip(*scroll + 1)
                            .position(|l| l.starts_with("diff --git"))
                        {
                            *scroll += p + 1;
                        }
                    }
                    KeyCode::Char('p') => {
                        if let Some(p) = lines[..*scroll]
                            .iter()
                            .rposition(|l| l.starts_with("diff --git"))
                        {
                            *scroll = p;
                        }
                    }
                    _ => {}
                }
                return;
            }
            Overlay::Agents { focus } => {
                match k.code {
                    KeyCode::Esc | KeyCode::Char('q') => self.overlay = Overlay::None,
                    KeyCode::Char('1') => *focus = Some(0),
                    KeyCode::Char('2') => *focus = Some(1),
                    KeyCode::Char('3') => *focus = Some(2),
                    KeyCode::Char('0') | KeyCode::Char('a') => *focus = None,
                    KeyCode::Left => *focus = Some(focus.map(|f| (f + 2) % 3).unwrap_or(0)),
                    KeyCode::Right | KeyCode::Tab => {
                        *focus = Some(focus.map(|f| (f + 1) % 3).unwrap_or(0))
                    }
                    _ => {}
                }
                return;
            }
            Overlay::Tasks { scroll } => {
                match k.code {
                    KeyCode::Esc | KeyCode::Char('q') => self.overlay = Overlay::None,
                    KeyCode::Up => *scroll = scroll.saturating_sub(1),
                    KeyCode::Down => *scroll += 1,
                    _ => {}
                }
                return;
            }
        }
        // global shortcuts
        if ctrl {
            match k.code {
                KeyCode::Char('c') => {
                    if self.running {
                        self.interrupt(None);
                        self.note("interrupting active workers (press Ctrl+C again to force quit)");
                        if self
                            .ctrl_c
                            .map(|t| t.elapsed() < Duration::from_secs(2))
                            .unwrap_or(false)
                        {
                            self.quit = true;
                        }
                        self.ctrl_c = Some(Instant::now());
                    } else if !self.composer.is_empty() {
                        self.composer.clear();
                    } else if self
                        .ctrl_c
                        .map(|t| t.elapsed() < Duration::from_secs(2))
                        .unwrap_or(false)
                    {
                        self.quit = true;
                    } else {
                        self.ctrl_c = Some(Instant::now());
                        self.note("press Ctrl+C again to exit");
                    }
                    return;
                }
                KeyCode::Char('d') if self.composer.is_empty() => {
                    self.quit = true;
                    return;
                }
                KeyCode::Char('p') => {
                    self.open_palette();
                    return;
                }
                KeyCode::Char('k') => {
                    self.open_model_picker();
                    return;
                }
                KeyCode::Char('e') => {
                    self.open_effort_picker();
                    return;
                }
                KeyCode::Char('a') if self.composer.is_empty() => {
                    self.overlay = Overlay::Agents { focus: None };
                    return;
                }
                KeyCode::Char('t') => {
                    self.overlay = Overlay::Tasks { scroll: 0 };
                    return;
                }
                KeyCode::Char('g') => {
                    self.command("/diff");
                    return;
                }
                KeyCode::Char('r') => {
                    self.command("/resume");
                    return;
                }
                KeyCode::Char('n') => {
                    self.open_providers();
                    return;
                }
                KeyCode::Char('x') => {
                    if self.active_nodes().len() > 1 {
                        self.open_interrupt_picker()
                    } else {
                        self.interrupt(None)
                    }
                    return;
                }
                KeyCode::Char('b') => {
                    self.sidebar = !self.sidebar;
                    return;
                }
                KeyCode::Char('o') => {
                    if let Some(m) = self
                        .messages
                        .iter_mut()
                        .rev()
                        .find(|m| m.kind == Kind::Tool)
                    {
                        m.expanded = !m.expanded;
                    }
                    return;
                }
                KeyCode::Char('j') => {
                    self.composer.insert('\n');
                    return;
                }
                KeyCode::Char('u') => {
                    self.composer.kill_to_start();
                    return;
                }
                KeyCode::Char('w') => {
                    self.composer.kill_word();
                    return;
                }
                KeyCode::Char('l') => {
                    self.messages.clear();
                    self.live_msg = None;
                    return;
                }
                KeyCode::Home => {
                    self.scroll_back = usize::MAX / 2;
                    return;
                }
                _ => {}
            }
        }
        match k.code {
            KeyCode::F(1) => self.overlay = Overlay::Help { scroll: 0 },
            KeyCode::BackTab => {
                let i = MODES
                    .iter()
                    .position(|(m, _)| *m == self.settings.mode)
                    .unwrap_or(1);
                self.settings.mode = MODES[(i + 1) % MODES.len()].0.to_string();
            }
            KeyCode::Enter if alt || k.modifiers.contains(KeyModifiers::SHIFT) => {
                self.composer.insert('\n')
            }
            KeyCode::Enter => {
                let m = self.slash_matches();
                let t = self.composer.text();
                if !m.is_empty() && !m.iter().any(|(c, _, _)| *c == t) {
                    let pick = m[self.slash_sel.min(m.len() - 1)].0;
                    self.composer.set(pick);
                    if !t.contains(' ')
                        && COMMANDS.iter().any(|(c, a, _)| *c == pick && a.is_empty())
                    {
                        self.submit();
                    } else {
                        self.composer.insert(' ');
                    }
                } else if t.ends_with('\\') {
                    self.composer.backspace();
                    self.composer.insert('\n');
                } else {
                    self.submit();
                }
            }
            KeyCode::Tab => {
                let m = self.slash_matches();
                if let Some(c) = m.get(self.slash_sel.min(m.len().saturating_sub(1))) {
                    self.composer.set(&format!("{} ", c.0));
                }
            }
            KeyCode::Esc => {
                if self.running {
                    self.note("Esc: use Ctrl+X to interrupt a worker, Ctrl+C to interrupt all");
                } else {
                    self.composer.clear();
                    self.scroll_back = 0;
                }
            }
            KeyCode::Backspace => self.composer.backspace(),
            KeyCode::Delete => self.composer.delete(),
            KeyCode::Left => self.composer.left(),
            KeyCode::Right => self.composer.right(),
            KeyCode::Home => self.composer.home(),
            KeyCode::End => {
                if self.composer.is_empty() {
                    self.scroll_back = 0
                } else {
                    self.composer.end()
                }
            }
            KeyCode::Up => {
                if !self.slash_matches().is_empty() {
                    self.slash_sel = self.slash_sel.saturating_sub(1);
                } else if self.composer.is_empty()
                    || (self.composer.on_first_line() && self.composer.cur == 0)
                {
                    self.composer.history_prev();
                } else {
                    self.composer.up();
                }
            }
            KeyCode::Down => {
                let n = self.slash_matches().len();
                if n > 0 {
                    self.slash_sel = (self.slash_sel + 1).min(n - 1);
                } else if self.composer.on_last_line() {
                    self.composer.history_next();
                } else {
                    self.composer.down();
                }
            }
            KeyCode::PageUp => self.scroll_back = self.scroll_back.saturating_add(10),
            KeyCode::PageDown => self.scroll_back = self.scroll_back.saturating_sub(10),
            KeyCode::Char('?') if self.composer.is_empty() => {
                self.overlay = Overlay::Help { scroll: 0 }
            }
            KeyCode::Char(c) if !ctrl => {
                self.composer.insert(c);
                self.slash_sel = 0;
            }
            _ => {}
        }
    }

    pub fn on_mouse(&mut self, kind: MouseEventKind) {
        let up = matches!(kind, MouseEventKind::ScrollUp);
        let down = matches!(kind, MouseEventKind::ScrollDown);
        match &mut self.overlay {
            Overlay::Diff { scroll, lines, .. } => {
                if up {
                    *scroll = scroll.saturating_sub(3)
                } else if down {
                    *scroll = (*scroll + 3).min(lines.len().saturating_sub(1))
                }
            }
            Overlay::None => {
                if up {
                    self.scroll_back = self.scroll_back.saturating_add(3)
                } else if down {
                    self.scroll_back = self.scroll_back.saturating_sub(3)
                }
            }
            _ => {}
        }
    }

    pub fn paste(&mut self, s: &str) {
        if matches!(self.overlay, Overlay::None) {
            self.composer.paste(s);
        } else if let Overlay::Picker { filter, .. } = &mut self.overlay {
            filter.push_str(&s.replace('\n', " "));
        }
    }

    pub fn tick(&mut self) {
        if self.be.is_some()
            && self.last_poll.elapsed() >= Duration::from_secs(2)
            && self.assignments.iter().any(|a| a["status"] != "accepted")
        {
            self.last_poll = Instant::now();
            self.req("assignments", json!({}), Pending::Assignments);
        }
        if let Some(t) = self.limit_wait {
            if t.elapsed() >= Duration::from_secs(60) && self.be.is_some() {
                self.limit_wait = Some(Instant::now());
                self.req("providers", json!({"names": ["openai"]}), Pending::Misc);
            }
        }
        if let Some((t, _)) = &self.footer_note {
            if t.elapsed() >= Duration::from_secs(5) {
                self.footer_note = None;
            }
        }
    }

    pub fn shutdown(&mut self) {
        if self.running {
            self.interrupt(None);
            std::thread::sleep(Duration::from_millis(300));
        }
    }
}

pub fn is_limited(st: &Value) -> bool {
    st["allowance"]
        .as_object()
        .map(|o| {
            o.values().any(|w| {
                w.as_array()
                    .map(|a| {
                        a.iter().any(|x| {
                            x["usedPercent"]
                                .as_f64()
                                .map(|u| u >= 100.0)
                                .unwrap_or(false)
                        })
                    })
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

pub fn short(v: &Value) -> String {
    v.as_str().unwrap_or("").chars().take(8).collect()
}

pub fn glyph(status: &str) -> &'static str {
    match status {
        "done" | "verified" | "reported" | "accepted" | "passed" => "✓",
        "running" | "active" | "claimed" => "◐",
        "pending" | "planned" | "new" => "○",
        "blocked" | "paused" | "awaiting-user" => "◌",
        "failed" | "lost" | "cancelled" => "✕",
        _ => "·",
    }
}

#[allow(dead_code)]
pub fn render_md(s: &str, w: usize) -> Vec<Line<'static>> {
    md::render(s, w)
}
