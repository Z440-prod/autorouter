//! Local measurements of what each provider turn is made of. They are counted from bytes already
//! in hand, stored on the attempt as `context`, and change nothing that is sent.

use super::{Run, string};
use crate::fusion::{protocol::encode, sha256};
use autorouter_core::task::AttemptStatus;
use serde_json::{Value, json};

/// The prompt members that hold evidence which may have been sent before.
const EVIDENCE: [&str; 3] = ["source", "knowledge", "handoffs"];

fn bytes(value: &Value) -> usize {
    if value.is_null() {
        0
    } else {
        encode(value).len()
    }
}

impl Run {
    /// Measures a prompt before it is sent. `previous` is the last prompt given to this provider
    /// by this process, so a resumed task starts again from zero.
    pub(super) fn measure(
        &self,
        node: &str,
        provider: &str,
        model: &str,
        prompt: &Value,
        raw: &str,
        previous: Option<&str>,
    ) -> Value {
        let earlier: Vec<&Value> = self
            .task
            .attempts
            .iter()
            .filter(|a| a.provider == provider)
            .filter_map(|a| a.rest.get("context"))
            .collect();
        let sent = |hash: &str| {
            earlier.iter().any(|c| {
                c["items"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|i| i == hash))
            })
        };
        let mut items = Vec::new();
        let mut repeated = 0;
        for key in EVIDENCE {
            for item in prompt[key].as_array().into_iter().flatten() {
                let text = encode(item);
                let hash: String = sha256(text.as_bytes()).chars().take(16).collect();
                if sent(&hash) {
                    repeated += text.len();
                }
                items.push(Value::from(hash));
            }
        }
        let switched = self
            .task
            .attempts
            .iter()
            .rev()
            .find(|a| a.rest.get("node").and_then(Value::as_str) == Some(node))
            .is_some_and(|a| {
                a.provider != provider || a.rest.get("model").map_or("", string) != model
            });
        let prefix = previous.map_or(0, |p| {
            p.bytes()
                .zip(raw.bytes())
                .take_while(|(a, b)| a == b)
                .count()
        });
        json!({
            "policy_bytes": bytes(&prompt["policy"]),
            "instruction_bytes": bytes(&prompt["instruction"]),
            "memory_bytes": bytes(&prompt["knowledge"]),
            "repository_bytes": bytes(&prompt["source"]),
            "tool_declaration_bytes": bytes(&self.tool_specs()),
            "history_bytes": bytes(&prompt["handoffs"]),
            "repeated_bytes": repeated,
            "model_switch_bytes": if switched { raw.len() } else { 0 },
            "cacheable_prefix_bytes": prefix,
            "tool_result_bytes": 0,
            "items": items,
        })
    }

    /// Adds a tool reply to the turn that asked for it.
    pub(super) fn measure_tool_result(&mut self, length: usize) {
        let Some(attempt) = self
            .task
            .attempts
            .iter_mut()
            .rev()
            .find(|a| a.status == AttemptStatus::Active)
        else {
            return;
        };
        if let Some(context) = attempt.rest.get_mut("context") {
            let so_far = context["tool_result_bytes"].as_u64().unwrap_or(0);
            context["tool_result_bytes"] = (so_far + length as u64).into();
        }
    }
}
