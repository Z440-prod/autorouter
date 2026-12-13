//! Rendering. Only measured values are shown; unknown stays "unknown".
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;
use serde_json::Value;
use unicode_width::UnicodeWidthStr;

use crate::app::*;
use crate::md;
use crate::theme::*;

fn name_of(p: &str) -> &'static str {
    match p {
        "openai" => "OpenAI Codex",
        "anthropic" => "Anthropic Claude Code",
        "local" => "Local Qwen",
        _ => "Mock",
    }
}
fn short_name(p: &str) -> &'static str {
    match p {
        "openai" => "Codex",
        "anthropic" => "Claude",
        "local" => "Qwen",
        _ => "Mock",
    }
}

pub struct PInfo {
    pub glyph: &'static str,
    pub style: Style,
    pub word: String,
    pub rows: Vec<(&'static str, String)>,
    pub hint: Option<String>,
}

fn trunc(s: &str, w: usize) -> String {
    if s.width() <= w {
        return s.to_string();
    }
    let mut out = String::new();
    let mut n = 0;
    for c in s.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if n + cw + 1 > w {
            break;
        }
        out.push(c);
        n += cw;
    }
    out.push('…');
    out
}

pub fn provider_info(app: &App, p: &str) -> PInfo {
    let prov = app.providers.get(p);
    let st = prov.map(|x| x.status.clone()).unwrap_or(Value::Null);
    let conn = st["connection"].as_str().unwrap_or("unknown").to_string();
    let task = app.task.as_ref();
    let attempts: Vec<&Value> = task
        .and_then(|t| t["attempts"].as_array())
        .map(|a| a.iter().filter(|x| x["provider"] == p).collect())
        .unwrap_or_default();
    let active = attempts.iter().rev().find(|a| a["status"] == "active");
    let last = attempts.last();
    let usage = task.map(|t| t["usage"][p].clone()).unwrap_or(Value::Null);

    // allowance
    let mut limit = "not reported".to_string();
    let mut limited = false;
    if p == "openai" {
        let mut parts = vec![];
        if let Some(obj) = st["allowance"].as_object() {
            for (_, v) in obj {
                for w in v.as_array().into_iter().flatten() {
                    if let (Some(u), Some(m)) =
                        (w["usedPercent"].as_f64(), w["windowDurationMins"].as_u64())
                    {
                        parts.push(format!(
                            "{}% of {} used",
                            u,
                            if m % 60 == 0 {
                                format!("{}h", m / 60)
                            } else {
                                format!("{}m", m)
                            }
                        ));
                        if u >= 100.0 {
                            limited = true;
                        }
                    }
                }
            }
        }
        if !parts.is_empty() {
            limit = parts.join(" · ");
        }
    } else if p == "anthropic" {
        limit = "not observable (use /status in Claude Code)".into();
    } else {
        limit = "none (local)".into();
    }
    let attempt_limited = attempts.iter().any(|a| a["limited"] == true);
    if attempt_limited {
        limited = true;
    }

    let claude_pending: Vec<&Value> = if p == "anthropic" {
        app.assignments
            .iter()
            .filter(|a| a["status"] == "awaiting-user" || a["status"] == "claimed")
            .collect()
    } else {
        vec![]
    };

    // glyph and word
    let (glyph, style, word) = if prov.map(|x| x.probing).unwrap_or(true) {
        ("◐", warn(), "checking".to_string())
    } else if limited {
        ("✕", bad(), "rate-limited".to_string())
    } else if active.is_some() {
        ("◐", ok(), "running".to_string())
    } else {
        match (p, conn.as_str()) {
            ("anthropic", "native-handoff") => {
                if claude_pending.is_empty() {
                    ("◌", provider("anthropic"), "native session".to_string())
                } else {
                    ("◌", warn(), "awaiting you".to_string())
                }
            }
            ("local", _) if app.local["state"] == "ready" || conn == "connected" => {
                ("●", ok(), "ready".into())
            }
            ("local", _) if app.local["state"] == "starting" => ("◐", warn(), "loading".into()),
            ("local", _) => ("○", dim(), "offline".into()),
            (_, "connected") => ("●", ok(), "connected".into()),
            (_, "signed-out") => ("○", bad(), "signed out".into()),
            (_, "client-unavailable") => ("○", bad(), "not installed".into()),
            (_, c) => ("○", dim(), c.to_string()),
        }
    };

    // model/effort
    let connected = conn == "connected" || (p == "local" && app.local["state"] == "ready");
    let model = active
        .or(last)
        .and_then(|a| a["model"].as_str().map(String::from))
        .or_else(|| {
            if p == app.settings.provider.clone().unwrap_or_default()
                || (app.settings.provider.is_none() && p == "openai")
            {
                app.settings.model.clone()
            } else {
                None
            }
        })
        .or_else(|| {
            if connected {
                st["models"]
                    .as_array()
                    .and_then(|m| m.iter().find(|x| x["isDefault"] == true).or(m.first()))
                    .and_then(|m| m["model"].as_str().map(String::from))
            } else {
                None
            }
        });
    let effort = active
        .or(last)
        .and_then(|a| a["effort"].as_str().map(String::from))
        .or_else(|| {
            if p == "openai" {
                app.settings.effort.clone()
            } else {
                None
            }
        })
        .or_else(|| {
            if !connected || p != "openai" {
                return None;
            }
            let m = model.clone()?;
            st["models"]
                .as_array()?
                .iter()
                .find(|x| x["model"] == m.as_str())?["defaultReasoningEffort"]
                .as_str()
                .map(|e| format!("{} (default)", e))
        });

    // task / execution state
    let (cur, exec) = if let Some(a) = active {
        (
            a["node"].as_str().unwrap_or("?").to_string(),
            "running".to_string(),
        )
    } else if let Some(c) = claude_pending.first() {
        (
            c["node"].as_str().unwrap_or("?").to_string(),
            if c["status"] == "claimed" {
                "claimed in your Claude session".to_string()
            } else {
                "awaiting user-authorized session".to_string()
            },
        )
    } else if let Some(a) = last {
        (
            a["node"].as_str().unwrap_or("?").to_string(),
            a["status"].as_str().unwrap_or("?").to_string(),
        )
    } else {
        ("none".into(), "idle".into())
    };

    let tk = |k: &str| tokens(&usage["reported_tokens"][k]);
    let seconds = usage["seconds"].as_f64();
    let mut rows: Vec<(&'static str, String)> = vec![
        (
            "status",
            format!(
                "{}{}",
                word,
                if p == "local" && !connected {
                    if app.local["state"] == "starting" {
                        " — model loading".to_string()
                    } else {
                        " — worker not running".to_string()
                    }
                } else if let Some(e) = st["error"].as_str() {
                    format!(" — {}", e)
                } else {
                    String::new()
                }
            ),
        ),
        ("model", model.clone().unwrap_or_else(|| "unknown".into())),
        ("effort", effort.clone().unwrap_or_else(|| "unknown".into())),
        ("task", cur),
        ("state", exec),
        ("allowance", limit),
        (
            "tokens",
            if usage.is_null() {
                "no calls yet".into()
            } else {
                format!(
                    "in {} · out {} · cached {}",
                    tk("input"),
                    tk("output"),
                    tk("cached")
                )
            },
        ),
        (
            "elapsed",
            seconds.map(fmt_dur).unwrap_or_else(|| "–".into()),
        ),
        (
            "rate limit",
            if limited {
                "REACHED — work is checkpointed, limit is not bypassed".into()
            } else if p == "openai" && st["allowance"].is_object() {
                "not reached".into()
            } else {
                "unknown".into()
            },
        ),
        (
            "via",
            prov.map(|x| x.integration.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "–".into()),
        ),
    ];
    if p == "local" {
        rows.retain(|r| r.0 != "rate limit");
        let l = &app.local;
        if let Some(r) = l["resources"].as_object() {
            rows.push((
                "memory",
                format!(
                    "{:.1} GB resident",
                    r["rss_bytes"].as_f64().unwrap_or(0.0) / 1e9
                ),
            ));
        }
        if let Some(s) = l["settings"].as_object() {
            rows.push((
                "config",
                format!(
                    "threads {} · ctx {} · idle stop {}s",
                    s["threads"]
                        .as_u64()
                        .map(|x| x.to_string())
                        .unwrap_or_else(|| "auto".into()),
                    s["context"],
                    s["idle_seconds"]
                ),
            ));
        }
    }
    let hint = match (p, conn.as_str()) {
        ("openai", "signed-out") | ("openai", "unavailable") => Some("Run `codex login` in another terminal, then /providers → re-check.".to_string()),
        ("openai", _) if limited => Some("Continue with Qwen or hand a subtask to Claude (/handoff); resumes when the window resets.".to_string()),
        ("anthropic", "native-handoff") => Some(if claude_pending.is_empty() { "Native only: /handoff NODE, then /fusion-task in your Claude session.".to_string() } else { "Open Claude Code and run /fusion-task.".to_string() }),
        ("anthropic", "client-unavailable") => Some("Install Claude Code from code.claude.com.".to_string()),
        ("local", _) if !(app.local["state"] == "ready") && conn != "connected" => Some(if st["can_start"] == true || app.local["state"] == "offline" { "Offline. /local start launches the configured worker.".to_string() } else { "No llama.cpp server/model found.".to_string() }),
        _ => None,
    };
    PInfo {
        glyph,
        style,
        word,
        rows,
        hint,
    }
}

// ----------------------------------------------------------------------------------------- draw
pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    if area.width < 40 || area.height < 10 {
        f.render_widget(
            Paragraph::new("AutoRouter Fusion needs at least 40×10"),
            area,
        );
        return;
    }
    let w = area.width as usize;
    let comp_inner = w.saturating_sub(3);
    let (rows, cursor) = app.composer.layout(comp_inner);
    let max_rows = if area.height >= 36 {
        10
    } else if area.height >= 28 {
        7
    } else {
        4
    };
    let comp_h = rows.len().clamp(1, max_rows) as u16;
    let strip = if app.running { 1 } else { 0 };
    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(strip),
            Constraint::Length(1),
            Constraint::Length(comp_h),
            Constraint::Length(1),
        ])
        .split(area);
    draw_header(f, app, layout[0]);
    let body = layout[1];
    let show_side = app.sidebar
        && area.width >= 100
        && matches!(
            app.overlay,
            Overlay::None
                | Overlay::Picker { .. }
                | Overlay::Help { .. }
                | Overlay::Usage
                | Overlay::Diff { .. }
        );
    if show_side {
        let sw: u16 = if area.width >= 140 {
            46
        } else if area.width >= 120 {
            42
        } else {
            36
        };
        let parts = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(30), Constraint::Length(sw)])
            .split(body);
        draw_conversation(f, app, parts[0]);
        draw_sidebar(f, app, parts[1]);
    } else {
        draw_conversation(f, app, body);
    }
    if app.running {
        draw_strip(f, app, layout[2]);
    }
    draw_rule(f, app, layout[3]);
    // composer
    let start = if rows.len() > comp_h as usize {
        (cursor.0 + 1)
            .saturating_sub(comp_h as usize)
            .min(rows.len() - comp_h as usize)
    } else {
        0
    };
    let mut lines = vec![];
    for (i, r) in rows.iter().enumerate().skip(start).take(comp_h as usize) {
        let lead = if i == 0 {
            Span::styled("› ", accent().add_modifier(Modifier::BOLD))
        } else {
            Span::styled("  ", dim())
        };
        lines.push(Line::from(vec![lead, Span::raw(r.clone())]));
    }
    f.render_widget(Paragraph::new(lines), layout[4]);
    if matches!(app.overlay, Overlay::None) {
        let cx = layout[4].x + 2 + cursor.1 as u16;
        let cy = layout[4].y + (cursor.0.saturating_sub(start)) as u16;
        f.set_cursor_position((
            cx.min(area.right().saturating_sub(1)),
            cy.min(layout[4].bottom().saturating_sub(1)),
        ));
    }
    draw_footer(f, app, layout[5]);
    // slash suggestions
    let m = app.slash_matches();
    if !m.is_empty() && matches!(app.overlay, Overlay::None) {
        let n = m.len().min(8) as u16;
        let r = Rect {
            x: layout[4].x,
            y: layout[4].y.saturating_sub(n + 1),
            width: layout[4].width.min(72),
            height: n,
        };
        f.render_widget(Clear, r);
        let sel = app.slash_sel.min(m.len() - 1);
        let first = sel.saturating_sub(n as usize - 1);
        let lines: Vec<Line> = m
            .iter()
            .enumerate()
            .skip(first)
            .take(n as usize)
            .map(|(i, (c, a, d))| {
                let st = if i == sel {
                    selected()
                } else {
                    Style::default()
                };
                Line::from(vec![
                    Span::styled(format!(" {:<11}", c), st.add_modifier(Modifier::BOLD)),
                    Span::styled(
                        format!("{:<26}", a),
                        if i == sel { selected() } else { dim() },
                    ),
                    Span::styled(format!(" {}", d), if i == sel { selected() } else { dim() }),
                ])
            })
            .collect();
        f.render_widget(Paragraph::new(lines), r);
    }
    draw_overlay(f, app, area);
}

fn draw_header(f: &mut Frame, app: &App, r: Rect) {
    let mut left = vec![Span::styled(
        " ◆ AutoRouter Fusion",
        accent().add_modifier(Modifier::BOLD),
    )];
    let repo = app.hello["repository"]
        .as_str()
        .map(|p| p.rsplit('/').next().unwrap_or(p).to_string());
    if let Some(repo) = repo {
        let branch = app.hello["branch"]
            .as_str()
            .map(|b| format!("@{}", b))
            .unwrap_or_default();
        left.push(Span::styled(format!("  {}{}", repo, branch), dim()));
    } else if !app.hello.is_null() {
        left.push(Span::styled("  not in a Git repository", warn()));
    }
    let mut right = vec![];
    for p in PROVIDERS {
        let i = provider_info(app, p);
        right.push(Span::styled(format!("{} ", i.glyph), i.style));
        right.push(Span::styled(short_name(p), Style::default()));
        if r.width >= 110 {
            right.push(Span::styled(format!(" {}", i.word), dim()));
        }
        right.push(Span::raw("  "));
    }
    let lw: usize = left.iter().map(|s| s.content.width()).sum();
    let rw: usize = right.iter().map(|s| s.content.width()).sum();
    let pad = (r.width as usize).saturating_sub(lw + rw);
    let mut all = left;
    if pad > 0 {
        all.push(Span::raw(" ".repeat(pad)));
        all.extend(right);
    }
    f.render_widget(Paragraph::new(Line::from(all)), r);
}

fn draw_rule(f: &mut Frame, app: &App, r: Rect) {
    let s = &app.settings;
    let mut chips: Vec<String> = Vec::new();
    // Input size and attached specs come first so they stay visible on narrow terminals.
    let bytes = app.composer.text().len();
    let nl = app.composer.text().matches('\n').count();
    if bytes > 4000 {
        chips.push(format!("{} bytes", bytes));
    }
    if nl > 0 {
        chips.push(format!("{} lines", nl + 1));
    }
    if !s.specs.is_empty() {
        chips.push(format!("spec {}", s.specs.len()));
    }
    chips.push(format!("mode {}", s.mode.to_uppercase()));
    chips.push(format!(
        "lead {}",
        s.provider.clone().unwrap_or_else(|| "auto".into())
    ));
    if let Some(m) = &s.model {
        chips.push(format!("model {}", m));
    }
    if let Some(e) = &s.effort {
        chips.push(format!("effort {}", e));
    }
    if !s.files.is_empty() {
        chips.push(format!("edit {}", s.files.len()));
    }
    if let Some(v) = &s.verify {
        chips.push(format!("verify `{}`", v));
    }
    if s.plan_only {
        chips.push("plan-only".into());
    }
    if s.collaborate {
        chips.push("collab".into());
    }
    if s.mock.is_some() {
        chips.push("OFFLINE FIXTURE".into());
    }
    let text = format!(" {} ", chips.join(" · "));
    let tw = text.width();
    let fill = (r.width as usize).saturating_sub(tw + 2);
    let line = Line::from(vec![
        Span::styled("──", dim()),
        Span::styled(text, bold()),
        Span::styled("─".repeat(fill), dim()),
    ]);
    f.render_widget(Paragraph::new(line), r);
}

fn draw_footer(f: &mut Frame, app: &App, r: Rect) {
    let text = if let Some((_, n)) = &app.footer_note {
        n.clone()
    } else if app.running {
        "Ctrl+X interrupt worker · Ctrl+C interrupt all · Ctrl+T task graph · Ctrl+A agents"
            .to_string()
    } else if r.width >= 100 {
        "Enter send · Alt+Enter newline · / commands · Shift+Tab mode · Ctrl+P palette · Ctrl+K model · Ctrl+A agents · F1 help".to_string()
    } else {
        "Enter send · / commands · Ctrl+P palette · F1 help".to_string()
    };
    let usage = app.task.as_ref().map(|t| {
        let tk = &t["usage_total"]["reported_tokens"];
        if tk["input"].is_null() && tk["output"].is_null() {
            "tokens unknown".to_string()
        } else {
            format!(
                "tokens {} in · {} out",
                tokens(&tk["input"]),
                tokens(&tk["output"])
            )
        }
    });
    let right = usage.map(|u| format!(" {} ", u)).unwrap_or_default();
    let room = (r.width as usize).saturating_sub(right.width() + 1);
    let line = Line::from(vec![
        Span::styled(format!(" {}", trunc(&text, room)), dim()),
        Span::styled(
            " ".repeat(room.saturating_sub(trunc(&text, room).width() + 1)),
            dim(),
        ),
        Span::styled(right, dim()),
    ]);
    f.render_widget(Paragraph::new(line), r);
}

fn draw_strip(f: &mut Frame, app: &App, r: Rect) {
    let mut s = " Task running".to_string();
    if let Some(t) = &app.task {
        let nodes = t["nodes"].as_object();
        if let Some(n) = nodes {
            let done = n.values().filter(|v| v["status"] == "done").count();
            s.push_str(&format!(" · {}/{} subtasks staged", done, n.len()));
        }
        if let Some(a) = t["attempts"]
            .as_array()
            .and_then(|a| a.iter().rev().find(|x| x["status"] == "active"))
        {
            s.push_str(&format!(
                " · {} on {}",
                short_name(a["provider"].as_str().unwrap_or("")),
                a["node"].as_str().unwrap_or("")
            ));
        }
    }
    f.render_widget(
        Paragraph::new(Span::styled(trunc(&s, r.width as usize), accent())),
        r,
    );
}

fn section(title: &str, w: usize) -> Line<'static> {
    let t = format!(" {} ", title);
    let fill = w.saturating_sub(t.width() + 1);
    Line::from(vec![
        Span::styled(" ", dim()),
        Span::styled(t.trim_start().to_string(), bold()),
        Span::styled(" ", dim()),
        Span::styled("─".repeat(fill.saturating_sub(1)), dim()),
    ])
}

fn draw_sidebar(f: &mut Frame, app: &App, r: Rect) {
    let block = Block::default().borders(Borders::LEFT).border_style(dim());
    let inner = block.inner(r);
    f.render_widget(block, r);
    let w = inner.width as usize;
    let tall = inner.height >= 34;
    let mut lines: Vec<Line> = vec![section("Providers", w)];
    for p in PROVIDERS {
        let i = provider_info(app, p);
        lines.push(Line::from(vec![
            Span::styled(format!(" {} ", i.glyph), i.style),
            Span::styled(name_of(p), provider(p).add_modifier(Modifier::BOLD)),
            Span::styled(format!("  {}", i.word), dim()),
        ]));
        let get = |k: &str| {
            i.rows
                .iter()
                .find(|r| r.0 == k)
                .map(|r| r.1.clone())
                .unwrap_or_default()
        };
        let me = if get("model") == "unknown" && get("effort") == "unknown" {
            "model not reported".to_string()
        } else {
            format!("{} · {}", get("model"), get("effort"))
        };
        lines.push(Line::from(Span::styled(
            trunc(&format!("   {}", me), w),
            Style::default(),
        )));
        lines.push(Line::from(Span::styled(
            trunc(&format!("   {} · {}", get("task"), get("state")), w),
            dim(),
        )));
        if tall || p != "anthropic" {
            lines.push(Line::from(Span::styled(
                trunc(&format!("   {}", get("tokens")), w),
                dim(),
            )));
        }
        if tall {
            lines.push(Line::from(Span::styled(
                trunc(&format!("   limit {}", get("allowance")), w),
                dim(),
            )));
        }
    }
    lines.push(Line::default());
    lines.push(section("Task graph", w));
    lines.extend(graph_lines(app, w, false));
    lines.push(Line::default());
    lines.push(section("Activity", w));
    let used = lines.len();
    let room = (inner.height as usize).saturating_sub(used);
    let acts: Vec<&(String, String)> = app.activity.iter().rev().take(room.max(1)).collect();
    for (t, a) in acts.into_iter().rev() {
        lines.push(Line::from(vec![
            Span::styled(format!(" {} ", &t[..5]), dim()),
            Span::raw(trunc(a, w.saturating_sub(7))),
        ]));
    }
    if app.activity.is_empty() {
        lines.push(Line::from(Span::styled(" no activity yet", dim())));
    }
    // keep the tail visible
    let total = lines.len();
    let skip = total.saturating_sub(inner.height as usize);
    let shown: Vec<Line> = if skip > 0 && room < 2 {
        lines.into_iter().take(inner.height as usize).collect()
    } else {
        lines
    };
    f.render_widget(Paragraph::new(shown), inner);
}

fn graph_lines(app: &App, w: usize, verbose: bool) -> Vec<Line<'static>> {
    let mut out = vec![];
    let Some(t) = &app.task else {
        out.push(Line::from(Span::styled(" no task yet", dim())));
        return out;
    };
    out.push(Line::from(vec![
        Span::styled(format!(" {} ", short(&t["id"])), dim()),
        Span::styled(
            format!(
                "{} · {}",
                t["strategy"].as_str().unwrap_or("?"),
                t["status"].as_str().unwrap_or("?")
            ),
            bold(),
        ),
    ]));
    if let Some(nodes) = t["nodes"].as_object() {
        if nodes.is_empty() {
            out.push(Line::from(Span::styled(" single task (no graph)", dim())));
        }
        for (name, n) in nodes {
            let st = n["status"].as_str().unwrap_or("?");
            let sty = match st {
                "done" => ok(),
                "running" => accent(),
                "failed" | "blocked" => bad(),
                _ => dim(),
            };
            let deps = n["depends_on"]
                .as_array()
                .map(|d| {
                    d.iter()
                        .filter_map(|x| x.as_str())
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();
            let files = n["files"]
                .as_array()
                .map(|d| {
                    d.iter()
                        .filter_map(|x| x.as_str())
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();
            out.push(Line::from(vec![
                Span::styled(format!(" {} ", glyph(st)), sty),
                Span::styled(name.clone(), bold()),
                Span::styled(
                    format!(" {} {}", n["provider"].as_str().unwrap_or("–"), st),
                    dim(),
                ),
            ]));
            let mut meta = vec![];
            if !deps.is_empty() {
                meta.push(format!("after {}", deps));
            }
            if !files.is_empty() {
                meta.push(format!("edits {}", files));
            }
            if verbose || !meta.is_empty() {
                let text = format!("     {}", meta.join(" · "));
                out.push(Line::from(Span::styled(trunc(&text, w), dim())));
            }
            if verbose {
                if let Some(s) = n["summary"].as_str().or(n["objective"].as_str()) {
                    for l in md::plain_wrap(s, w.saturating_sub(6), Style::default())
                        .into_iter()
                        .take(3)
                    {
                        let mut spans = vec![Span::raw("     ")];
                        spans.extend(l.spans);
                        out.push(Line::from(spans));
                    }
                }
            }
        }
    }
    if let Some(v) = t["verification"].as_array() {
        let (p, n) = (
            v.iter().filter(|r| r["passed"] == true).count(),
            t["verify"].as_array().map(|a| a.len()).unwrap_or(0),
        );
        if n > 0 {
            out.push(Line::from(Span::styled(
                format!(" verification {}/{} passed", p, n),
                if p == n && n > 0 { ok() } else { dim() },
            )));
        }
    }
    if let Some(a) = t["review"].as_str() {
        out.push(Line::from(Span::styled(format!(" review {}", a), dim())));
    }
    for a in app.assignments.iter().filter(|a| a["task"] == t["id"]) {
        out.push(Line::from(Span::styled(
            format!(
                " ◌ claude native · {} · {}",
                a["node"].as_str().unwrap_or("?"),
                a["status"].as_str().unwrap_or("?")
            ),
            warn(),
        )));
    }
    out
}

fn message_lines(m: &mut Message, w: usize) -> Vec<Line<'static>> {
    if let Some((cw, rev, l)) = &m.cache {
        if *cw == w && *rev == m.rev {
            return l.clone();
        }
    }
    let mut out: Vec<Line<'static>> = vec![];
    let body = w.saturating_sub(2).max(10);
    match m.kind {
        Kind::User => {
            let lines = md::plain_wrap(&m.text, w.saturating_sub(2), Style::default());
            for (i, l) in lines.into_iter().enumerate() {
                let mut v = vec![Span::styled(if i == 0 { "› " } else { "  " }, user())];
                v.extend(l.spans);
                out.push(Line::from(v));
            }
        }
        Kind::Assistant | Kind::Notice | Kind::Error => {
            let (g, st) = match m.kind {
                Kind::Error => ("✕ ", bad()),
                Kind::Notice => ("ℹ ", dim()),
                _ => ("◆ ", accent()),
            };
            out.push(Line::from(vec![
                Span::styled(g, st),
                Span::styled(m.title.clone(), st.add_modifier(Modifier::BOLD)),
            ]));
            for l in md::render(&m.text, body) {
                let mut v = vec![Span::raw("  ")];
                v.extend(l.spans);
                out.push(Line::from(v));
            }
        }
        Kind::Tool => {
            out.push(Line::from(vec![
                Span::styled(if m.expanded { "▾ " } else { "▸ " }, dim()),
                Span::styled(m.title.clone(), bold()),
            ]));
            if m.expanded {
                for l in m.text.lines() {
                    out.push(Line::from(vec![
                        Span::styled("  │ ", dim()),
                        Span::raw(trunc(l, body.saturating_sub(2))),
                    ]));
                }
            }
        }
    }
    out.push(Line::default());
    m.cache = Some((w, m.rev, out.clone()));
    out
}

fn draw_conversation(f: &mut Frame, app: &mut App, r: Rect) {
    let w = r.width as usize;
    if app.messages.is_empty() {
        draw_start(f, app, r);
        return;
    }
    let mut all: Vec<Line<'static>> = vec![];
    for m in app.messages.iter_mut() {
        all.extend(message_lines(m, w.saturating_sub(1)));
    }
    let h = r.height as usize;
    let max_back = all.len().saturating_sub(h);
    if app.scroll_back > max_back {
        app.scroll_back = max_back;
    }
    let end = all.len() - app.scroll_back;
    let start = end.saturating_sub(h);
    let shown: Vec<Line> = all[start..end].to_vec();
    f.render_widget(
        Paragraph::new(shown),
        Rect {
            x: r.x + 1,
            y: r.y,
            width: r.width.saturating_sub(1),
            height: r.height,
        },
    );
    if app.scroll_back > 0 {
        let t = format!(" ↓ {} more lines · End ", app.scroll_back);
        let tw = t.width() as u16;
        f.render_widget(
            Paragraph::new(Span::styled(t, selected())),
            Rect {
                x: r.right().saturating_sub(tw + 1),
                y: r.bottom().saturating_sub(1),
                width: tw,
                height: 1,
            },
        );
    }
}

fn draw_start(f: &mut Frame, app: &App, r: Rect) {
    let mut lines: Vec<Line> = vec![];
    let pad = |s: &str| format!("  {}", s);
    lines.push(Line::default());
    lines.push(Line::from(vec![
        Span::styled(
            "  ◆ AutoRouter Fusion",
            accent().add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  {}", app.hello["version"].as_str().unwrap_or("")),
            dim(),
        ),
    ]));
    lines.push(Line::from(Span::styled(
        pad("One engineering environment for Codex, Claude Code and local Qwen."),
        dim(),
    )));
    lines.push(Line::from(Span::styled(
        trunc(
            &pad("Describe an objective; Fusion routes, delegates and verifies it independently."),
            r.width as usize,
        ),
        dim(),
    )));
    lines.push(Line::default());
    if r.height >= 14 {
        for p in PROVIDERS {
            let i = provider_info(app, p);
            let get = |k: &str| {
                i.rows
                    .iter()
                    .find(|r| r.0 == k)
                    .map(|r| r.1.clone())
                    .unwrap_or_default()
            };
            let detail = match p {
                "openai" => format!("{} · {}", get("model"), get("allowance")),
                "anthropic" => "via MCP · usage not observable".to_string(),
                _ => format!(
                    "{} · {}",
                    get("model"),
                    if app.local["state"] == "ready" {
                        "loopback ready".to_string()
                    } else {
                        "start with /local start".to_string()
                    }
                ),
            };
            lines.push(Line::from(vec![
                Span::styled(format!("  {} ", i.glyph), i.style),
                Span::styled(
                    format!("{:<22}", name_of(p)),
                    provider(p).add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("{:<16}", i.word), i.style),
                Span::styled(trunc(&detail, (r.width as usize).saturating_sub(46)), dim()),
            ]));
            if let Some(h) = &i.hint {
                if r.height >= 20 {
                    lines.push(Line::from(Span::styled(
                        format!("      {}", trunc(h, (r.width as usize).saturating_sub(8))),
                        dim(),
                    )));
                }
            }
        }
        lines.push(Line::default());
    }
    if app.hello["repository"].is_null() && !app.hello.is_null() {
        lines.push(Line::from(Span::styled(pad("Not inside a Git repository: tasks work on committed content. cd into one and relaunch."), warn())));
        lines.push(Line::default());
    }
    if r.height >= 18 {
        for (k, d) in [
            ("Enter", "send objective"),
            ("Alt+Enter", "new line (paste keeps everything)"),
            ("/", "commands"),
            (
                "Shift+Tab",
                "cycle mode: eco · auto · turbo · deep · manual",
            ),
            ("Ctrl+P", "command palette"),
            ("Ctrl+A", "provider panels side by side"),
            ("F1", "all shortcuts"),
        ] {
            lines.push(Line::from(vec![
                Span::styled(format!("  {:<10}", k), bold()),
                Span::styled(d.to_string(), dim()),
            ]));
        }
    } else {
        lines.push(Line::from(Span::styled(
            pad("Enter send · / commands · Ctrl+P palette · F1 help"),
            dim(),
        )));
    }
    f.render_widget(Paragraph::new(lines), r);
}

// ------------------------------------------------------------------------------------- overlays
fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width.saturating_sub(2));
    let h = h.min(area.height.saturating_sub(2));
    Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) / 2,
        width: w,
        height: h,
    }
}

fn panel(f: &mut Frame, r: Rect, title: &str) -> Rect {
    f.render_widget(Clear, r);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(accent())
        .title(Span::styled(format!(" {} ", title), bold()));
    let inner = block.inner(r);
    f.render_widget(block, r);
    inner
}

fn draw_overlay(f: &mut Frame, app: &mut App, area: Rect) {
    match &app.overlay {
        Overlay::None => {}
        Overlay::Picker {
            title,
            items,
            sel,
            filter,
            ..
        } => {
            let visible: Vec<&PickItem> = items
                .iter()
                .filter(|i| {
                    filter.is_empty()
                        || i.label.to_lowercase().contains(&filter.to_lowercase())
                        || i.detail.to_lowercase().contains(&filter.to_lowercase())
                })
                .collect();
            let h = (visible.len() as u16 + 4)
                .min(area.height.saturating_sub(4))
                .max(6);
            let r = centered(area, area.width.min(88), h);
            let inner = panel(f, r, title);
            let mut lines = vec![
                Line::from(vec![
                    Span::styled("filter › ", dim()),
                    Span::raw(filter.clone()),
                ]),
                Line::default(),
            ];
            let room = inner.height.saturating_sub(2) as usize;
            let first = sel.saturating_sub(room.saturating_sub(1));
            for (i, it) in visible.iter().enumerate().skip(first).take(room) {
                let st = if i == *sel {
                    selected()
                } else {
                    Style::default()
                };
                let label = format!(" {:<34}", trunc(&it.label, 34));
                let detail = trunc(&it.detail, (inner.width as usize).saturating_sub(37));
                lines.push(Line::from(vec![
                    Span::styled(label, st.add_modifier(Modifier::BOLD)),
                    Span::styled(detail, if i == *sel { selected() } else { dim() }),
                ]));
            }
            if visible.is_empty() {
                lines.push(Line::from(Span::styled(" no match", dim())));
            }
            f.render_widget(Paragraph::new(lines), inner);
            let _ = (title,);
        }
        Overlay::Help { scroll } => {
            let scroll = *scroll;
            let r = centered(area, 84, area.height.saturating_sub(2));
            let inner = panel(
                f,
                r,
                "Shortcuts and commands · ↑/↓ PgUp/PgDn scroll · Esc closes",
            );
            let mut lines: Vec<Line> = vec![];
            for (k, d) in [
                ("Enter", "send"),
                (
                    "Alt+Enter · Ctrl+J · trailing \\",
                    "new line (bracketed paste is always kept verbatim)",
                ),
                ("Shift+Tab", "cycle execution mode"),
                ("Ctrl+P", "command palette"),
                ("Ctrl+K / Ctrl+E", "model / reasoning effort"),
                (
                    "Ctrl+A",
                    "agents: three provider panels (1/2/3 focus, 0 all)",
                ),
                ("Ctrl+T", "expanded task graph and activity"),
                ("Ctrl+G", "diff viewer (n/p next/prev file)"),
                ("Ctrl+R", "sessions / resume"),
                ("Ctrl+N", "provider connections"),
                ("Ctrl+X", "interrupt one worker"),
                ("Ctrl+C", "interrupt all workers; twice to quit when idle"),
                ("Ctrl+O", "expand/collapse last tool output"),
                ("Ctrl+B", "toggle sidebar"),
                ("PgUp/PgDn · wheel", "scroll conversation"),
                ("Ctrl+U / Ctrl+W", "delete to line start / word"),
                ("Ctrl+L", "clear view"),
            ] {
                lines.push(Line::from(vec![
                    Span::styled(format!(" {:<34}", k), bold()),
                    Span::styled(d.to_string(), dim()),
                ]));
            }
            lines.push(Line::default());
            for (c, a, d) in COMMANDS.iter() {
                lines.push(Line::from(vec![
                    Span::styled(format!(" {:<11}", c), accent()),
                    Span::styled(format!("{:<31}", a), dim()),
                    Span::raw(d.to_string()),
                ]));
            }
            let max = lines.len().saturating_sub(inner.height as usize);
            let off = scroll.min(max);
            let more = if off < max {
                format!(" ↓ {} more ", max - off)
            } else {
                String::new()
            };
            let shown: Vec<Line> = lines
                .into_iter()
                .skip(off)
                .take(inner.height as usize)
                .collect();
            f.render_widget(Paragraph::new(shown), inner);
            if !more.is_empty() {
                let w = more.width() as u16;
                f.render_widget(
                    Paragraph::new(Span::styled(more, selected())),
                    Rect {
                        x: r.right().saturating_sub(w + 2),
                        y: r.bottom().saturating_sub(1),
                        width: w,
                        height: 1,
                    },
                );
            }
        }
        Overlay::Usage => {
            let r = centered(area, 84, 18);
            let inner = panel(f, r, "Usage · reported by providers only · Esc closes");
            let mut lines: Vec<Line> = vec![];
            match &app.task {
                None => lines.push(Line::from(Span::styled(
                    " No task in this session yet. Unknown values stay unknown.",
                    dim(),
                ))),
                Some(t) => {
                    lines.push(Line::from(Span::styled(
                        format!(
                            " task {} · {}",
                            short(&t["id"]),
                            t["status"].as_str().unwrap_or("")
                        ),
                        bold(),
                    )));
                    lines.push(Line::default());
                    lines.push(Line::from(Span::styled(
                        format!(
                            " {:<24}{:>9}{:>9}{:>9}{:>9}{:>7}{:>9}",
                            "provider", "input", "uncached", "cached", "output", "calls", "seconds"
                        ),
                        dim(),
                    )));
                    for p in PROVIDERS.iter().chain(["mock"].iter()) {
                        let u = &t["usage"][*p];
                        if u.is_null() {
                            continue;
                        }
                        let k = |x: &str| tokens(&u["reported_tokens"][x]);
                        lines.push(Line::from(format!(
                            " {:<24}{:>9}{:>9}{:>9}{:>9}{:>7}{:>9}",
                            name_of(p),
                            k("input"),
                            k("uncached"),
                            k("cached"),
                            k("output"),
                            u["calls"],
                            u["seconds"].as_f64().map(fmt_dur).unwrap_or_default()
                        )));
                    }
                    let u = &t["usage_total"];
                    lines.push(Line::from(Span::styled(
                        format!(
                            " {:<24}{:>9}{:>9}{:>9}{:>9}{:>7}{:>9}",
                            "TOTAL (system)",
                            tokens(&u["reported_tokens"]["input"]),
                            tokens(&u["reported_tokens"]["uncached"]),
                            tokens(&u["reported_tokens"]["cached"]),
                            tokens(&u["reported_tokens"]["output"]),
                            u["calls"],
                            u["seconds"].as_f64().map(fmt_dur).unwrap_or_default()
                        ),
                        bold(),
                    )));
                    lines.push(Line::default());
                    lines.push(Line::from(Span::styled(format!(" calls with token reports: {} of {} · paid cost: none (no paid inference)", u["calls_with_token_usage"], u["calls"]), dim())));
                    lines.push(Line::from(Span::styled(
                        " Budget: ".to_string()
                            + &format!(
                                "{} tokens · {} calls · {}s",
                                t["limits"]["tokens"], t["limits"]["calls"], t["limits"]["seconds"]
                            ),
                        dim(),
                    )));
                    lines.push(Line::from(Span::styled(" Claude subscription usage is not observable; use /status inside Claude Code.", dim())));
                }
            }
            f.render_widget(Paragraph::new(lines), inner);
        }
        Overlay::Diff {
            title,
            lines,
            scroll,
        } => {
            let inner = panel(
                f,
                Rect {
                    x: area.x,
                    y: area.y,
                    width: area.width,
                    height: area.height,
                },
                &format!("{} · j/k scroll · n/p file · q closes", title),
            );
            let h = inner.height as usize;
            let shown: Vec<Line> = lines
                .iter()
                .skip(*scroll)
                .take(h)
                .map(|l| {
                    Line::from(md::diff_span(
                        &l.chars().take(inner.width as usize).collect::<String>(),
                    ))
                })
                .collect();
            f.render_widget(Paragraph::new(shown), inner);
            let pos = format!(" {}/{} ", scroll + 1, lines.len());
            f.render_widget(
                Paragraph::new(Span::styled(pos.clone(), dim())),
                Rect {
                    x: area.right().saturating_sub(pos.len() as u16 + 2),
                    y: area.bottom().saturating_sub(1),
                    width: pos.len() as u16,
                    height: 1,
                },
            );
        }
        Overlay::Agents { focus } => {
            let focus = *focus;
            let inner = panel(f, area, "Agents · ←/→ or 1 2 3 focus · 0 all · Esc closes");
            let cols: Vec<usize> = match focus {
                Some(i) => vec![i],
                None => vec![0, 1, 2],
            };
            let constraints: Vec<Constraint> = cols
                .iter()
                .map(|_| Constraint::Ratio(1, cols.len() as u32))
                .collect();
            let parts = Layout::default()
                .direction(Direction::Horizontal)
                .constraints(constraints)
                .split(inner);
            for (n, &ci) in cols.iter().enumerate() {
                let p = PROVIDERS[ci];
                let info = provider_info(app, p);
                let pr = parts[n];
                let w = pr.width.saturating_sub(2) as usize;
                let mut lines = vec![
                    Line::from(vec![
                        Span::styled(format!("{} ", info.glyph), info.style),
                        Span::styled(name_of(p), provider(p).add_modifier(Modifier::BOLD)),
                    ]),
                    Line::from(Span::styled("─".repeat(w), dim())),
                ];
                for (k, v) in &info.rows {
                    let label = format!("{:<11}", k);
                    let wrapped = md::plain_wrap(v, w.saturating_sub(11).max(8), Style::default());
                    for (i, l) in wrapped.into_iter().enumerate() {
                        let mut spans = vec![Span::styled(
                            if i == 0 {
                                label.clone()
                            } else {
                                " ".repeat(11)
                            },
                            dim(),
                        )];
                        spans.extend(l.spans);
                        lines.push(Line::from(spans));
                    }
                }
                if let Some(h) = &info.hint {
                    lines.push(Line::default());
                    for l in md::plain_wrap(h, w, warn()) {
                        lines.push(l);
                    }
                }
                // this provider's recent activity
                lines.push(Line::default());
                lines.push(Line::from(Span::styled("activity", bold())));
                let mut mine: Vec<&(String, String)> = app
                    .activity
                    .iter()
                    .filter(|(_, a)| {
                        a.contains(short_name(p).to_lowercase().as_str()) || a.contains(p)
                    })
                    .collect();
                let keep = (pr.height as usize).saturating_sub(lines.len()).max(1);
                if mine.len() > keep {
                    mine = mine.split_off(mine.len() - keep);
                }
                for (t, a) in mine {
                    lines.push(Line::from(vec![
                        Span::styled(format!("{} ", &t[..5]), dim()),
                        Span::raw(trunc(a, w.saturating_sub(6))),
                    ]));
                }
                let block = Block::default()
                    .borders(if n + 1 < cols.len() {
                        Borders::RIGHT
                    } else {
                        Borders::NONE
                    })
                    .border_style(dim());
                let bi = block.inner(pr);
                f.render_widget(block, pr);
                f.render_widget(Paragraph::new(lines), bi);
            }
        }
        Overlay::Tasks { scroll } => {
            let inner = panel(
                f,
                area,
                "Task graph and live activity · ↑/↓ scroll · Esc closes",
            );
            let parts = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
                .split(inner);
            let w = parts[0].width as usize;
            let mut g = vec![section("Graph", w)];
            g.extend(graph_lines(app, w, true));
            f.render_widget(Paragraph::new(g).scroll((*scroll as u16, 0)), parts[0]);
            let mut a = vec![section("Activity", parts[1].width as usize)];
            for (t, x) in app
                .activity
                .iter()
                .rev()
                .take(parts[1].height as usize - 1)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
            {
                a.push(Line::from(vec![
                    Span::styled(format!(" {} ", t), dim()),
                    Span::raw(trunc(x, (parts[1].width as usize).saturating_sub(11))),
                ]));
            }
            f.render_widget(Paragraph::new(a), parts[1]);
        }
    }
}
