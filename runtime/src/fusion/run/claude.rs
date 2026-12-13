//! Claude roles. They are carried out by the operator's own Claude Code session, which claims them
//! through `fusion-mcp`: the orchestrator records a scoped assignment, pauses, and reads the result
//! from the task when it is resumed. It never calls Anthropic for a role.

use super::{Run, now, string};
use crate::fusion::{Fail, admit, claude_installed};
use serde_json::{Value, json};

/// (role, runs before the implementation, may write, what it is asked to do).
const ROLES: [(&str, bool, bool, &str); 6] = [
    (
        "architecture",
        true,
        false,
        "Assess the plan's architecture; recommend concrete changes.",
    ),
    (
        "investigation",
        true,
        false,
        "Independently investigate the repositories and report what the plan misses.",
    ),
    (
        "implementation",
        false,
        true,
        "Implement what remains of the objective with whole-file edits.",
    ),
    (
        "debugging",
        false,
        true,
        "Find defects in the candidate and fix them with whole-file edits.",
    ),
    (
        "security-review",
        false,
        false,
        "Review the candidate for security defects; list blockers only if unsafe.",
    ),
    (
        "code-review",
        false,
        false,
        "Review the candidate for correctness; list blockers only for real defects.",
    ),
];

#[derive(Clone, Copy, PartialEq)]
pub(super) enum When {
    Before,
    After,
}

impl Run {
    pub(super) fn wants_claude(&self) -> bool {
        self.get("claude").as_array().is_some_and(|r| !r.is_empty())
    }

    /// An objective that asks for Claude earns an independent review once there is a candidate.
    pub(super) fn offer_claude_review(&mut self) {
        if !self.wants_claude()
            && admit::asks_for_claude(&self.text("objective"))
            && claude_installed()
        {
            self.set("claude", json!(["code-review"]));
        }
    }

    /// Records the assignments due at this point, pauses until every one is submitted, and returns
    /// what they found.
    pub(super) fn await_claude(&mut self, when: When) -> Result<Vec<Value>, Fail> {
        let requested = crate::fusion::protocol::text_list(self.get("claude"));
        let mut waiting = Vec::new();
        for role in &requested {
            let Some(&(_, before, writes, brief)) = ROLES.iter().find(|r| r.0 == role) else {
                return Err(Fail::Invalid(format!("Unknown Claude role {role}")));
            };
            if before != (when == When::Before) {
                continue;
            }
            let id = format!("claude-{role}");
            if !self.task.nodes.contains_key(&id) {
                let after = if before || !self.task.nodes.contains_key("implement") {
                    "investigate"
                } else {
                    "implement"
                };
                self.task.nodes.insert(
                    id.clone(),
                    json!({"id": id, "kind": "claude", "role": role, "objective": brief,
                        "files": [], "writes": writes, "depends_on": [after], "status": "pending",
                        "provider": "anthropic"}),
                );
                self.save("claude-assigned", json!({"node": id}))?;
                self.store
                    .assign(&self.task.id, &id, "anthropic", now())
                    .map_err(|e| Fail::Runtime(e.to_string()))?;
            }
            if self.node(&id)["status"] != "done" {
                waiting.push(id);
            }
        }
        if !waiting.is_empty() {
            return Err(Fail::Provider(format!(
                "Waiting for your Claude Code session on: {}. In {} run `claude` and then \
                 /fusion-task",
                waiting.join(", "),
                self.root.display()
            )));
        }
        Ok(self
            .claude_nodes()
            .filter(|n| {
                ROLES
                    .iter()
                    .any(|r| n["role"] == r.0 && r.1 == (when == When::Before))
            })
            .map(|n| {
                json!({"role": n["role"], "summary": n["handoff"]["summary"],
                    "findings": n["handoff"]["findings"]})
            })
            .collect())
    }

    fn claude_nodes(&self) -> impl Iterator<Item = &Value> {
        self.task.nodes.values().filter(|n| n["kind"] == "claude")
    }

    pub(super) fn claude_blockers(&self) -> Vec<String> {
        self.claude_nodes()
            .flat_map(|n| crate::fusion::protocol::text_list(&n["handoff"]["blockers"]))
            .collect()
    }

    pub(super) fn is_claude_node(&self, id: &str) -> bool {
        string(&self.node(id)["kind"]) == "claude"
    }
}
