//! The split-screen view of a run: one pane per frontier provider, redrawn at each checkpoint.
//! Only checkpoint receipts are shown; model text is never printed.

use super::{Run, string};
use crate::fusion::protocol::text_list;
use autorouter_core::task::AttemptStatus;
use std::io::{IsTerminal, Write};
use unicode_width::UnicodeWidthChar;

fn printable(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// Cuts to a number of terminal columns, marking the cut.
fn fit(text: &str, width: usize) -> String {
    let text = printable(text);
    let mut columns = 0;
    let mut shown = String::new();
    for character in text.chars() {
        columns += character.width().unwrap_or(0);
        if columns > width {
            shown.pop();
            shown.push('…');
            return shown;
        }
        shown.push(character);
    }
    shown
}

fn pad(text: &str, width: usize) -> String {
    format!("{text:<width$}")
}

impl Run {
    fn active(&self, provider: &str) -> Vec<String> {
        self.task
            .attempts
            .iter()
            .filter(|a| a.status == AttemptStatus::Active && a.provider == provider)
            .map(|a| {
                let field = |key: &str| a.rest.get(key).map_or("", string);
                format!("{} / {}", field("model"), field("node"))
            })
            .collect()
    }

    /// The two panes as one line, for output that is not a terminal.
    pub(super) fn panes(&self) -> String {
        let [codex, claude] = ["openai", "anthropic"].map(|name| {
            let active = self.active(name);
            if active.is_empty() {
                "idle".to_owned()
            } else {
                active.join(" | ")
            }
        });
        format!(
            "Codex {} │ Claude {}",
            pad(&printable(&codex), 34),
            printable(&claude)
        )
    }

    /// Redraws the alternate screen; the finished event restores the terminal.
    pub(super) fn screen(&self, event: &str, elapsed: f64, lead: &str, tokens: &str) {
        let mut out = std::io::stderr().lock();
        if event == "finished" {
            if self.screen_open.replace(false) {
                let _ = write!(out, "\x1b[?1049l");
                let _ = out.flush();
            }
            return;
        }
        let size = rustix::termios::tcgetwinsize(std::io::stderr()).ok();
        let (width, height) = size.map_or((80, 24), |s| (s.ws_col as usize, s.ws_row as usize));
        let half = width.saturating_sub(3).max(2) / 2;
        let cells = ["openai", "anthropic"].map(|name| {
            let active = self.active(name);
            let text = if active.is_empty() {
                "Idle".to_owned()
            } else {
                active.join(" · ")
            };
            pad(&fit(&text, half), half)
        });
        let nodes = &self.task.nodes;
        let done = nodes.values().filter(|n| n["status"] == "done").count();
        let candidate = self.get("integration")["commit"].clone();
        let passed = self
            .get("verification")
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["passed"] == true && r["revision"] == candidate)
            .count();
        let objective = printable(&self.text("objective"));
        let mut rows = vec![
            format!(
                "Fusion {}  {elapsed:.1}s elapsed, remaining time not estimated  lead {}",
                self.task.id,
                printable(lead)
            ),
            if objective.is_empty() {
                "Operator verification".to_owned()
            } else {
                objective
            },
            format!("{} │ Claude Code", pad("Codex", half)),
            cells.join(" │ "),
            "─".repeat(width),
            format!(
                "{done}/{} subtasks staged  ·  reported tokens {tokens}",
                nodes.len()
            ),
        ];
        for (name, node) in nodes {
            let depends = text_list(&node["depends_on"]);
            rows.push(format!(
                "{name:<14} {:<9} {}  depends on {}",
                string(&node["status"]),
                string(&node["provider"]),
                if depends.is_empty() {
                    "none".to_owned()
                } else {
                    depends.join(", ")
                }
            ));
        }
        let commands = self.get("verify").as_array().map_or(0, Vec::len);
        rows.push(format!("Verification  {passed}/{commands} commands passed"));
        rows.push(event.to_owned());
        rows.truncate(height.saturating_sub(1));
        let drawn: Vec<String> = rows.iter().map(|row| fit(row, width)).collect();
        let enter = if self.screen_open.replace(true) {
            ""
        } else {
            "\x1b[?1049h"
        };
        let _ = write!(out, "{enter}\x1b[H\x1b[2J{}", drawn.join("\n"));
        let _ = out.flush();
    }

    pub(super) fn full_screen(&self) -> bool {
        self.split && std::io::stderr().is_terminal()
    }
}
