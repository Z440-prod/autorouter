//! Experimental local-first execution: a model the operator already runs tries one small,
//! verifiable edit, and escalates with compact diagnostics when it cannot.

use super::{Run, string};
use crate::fusion::{
    Fail, atomic,
    protocol::{self, text_list},
    workbench::{MAIN, Options, Workbench, clip},
};
use autorouter_core::task::AttemptStatus;
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, time::Instant};

fn hundredths(value: f64) -> f64 {
    format!("{value:.2}").parse().unwrap_or(value)
}

/// The accepted attempt, its reply and the sources it saw, or why the attempt failed.
struct Trial {
    index: Option<usize>,
    text: String,
    source: serde_json::Map<String, Value>,
    problem: Option<Value>,
}

impl Run {
    fn trial(&mut self, node: &Value, trial: &mut Trial) -> Result<(), Fail> {
        let (prompt, source) = self.worker_prompt(node)?;
        trial.source = source;
        let id = string(&node["id"]).to_owned();
        let (index, text) = self.one(
            &id,
            "local",
            "implementation",
            prompt,
            protocol::handoff_schema(),
            None,
        )?;
        trial.index = Some(index);
        let data = protocol::handoff(&text, node, &trial.source)?;
        trial.text = text;
        let edits = data["edits"].as_array().cloned().unwrap_or_default();
        let blockers = data["blockers"].as_array().cloned().unwrap_or_default();
        if edits.is_empty() || !blockers.is_empty() {
            let shown: Vec<&Value> = blockers.iter().take(2).collect();
            trial.problem = Some(json!({"problem": "no usable edit", "blockers": shown}));
            return Ok(());
        }
        let mut bench = Workbench::new(
            vec![(MAIN.to_owned(), self.project.clone())],
            &self.directory,
            &self.state_root(),
            Options {
                writable: text_list(&node["files"]),
                rules: text_list(self.get("protect")),
                toolchains: self
                    .get("toolchains")
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
                origins: BTreeMap::from([(MAIN.to_owned(), self.root.display().to_string())]),
                persist: false,
            },
        )?;
        for edit in &edits {
            bench.put(MAIN, string(&edit["path"]), edit["text"].as_str())?;
        }
        let commands: Vec<Vec<String>> = self
            .get("verify")
            .as_array()
            .into_iter()
            .flatten()
            .map(text_list)
            .collect();
        for command in commands {
            let log = self.directory.join("local-check.log");
            let result = bench.run(&command, self.check_seconds(), &log, MAIN, true)?;
            if result.receipt["passed"] != true {
                trial.problem = Some(json!({"problem": "verification failed",
                    "exit_code": result.receipt["exit_code"],
                    "output": clip(&String::from_utf8_lossy(&result.output), 800, None)?,
                    "rejected_edit": clip(string(&edits[0]["text"]), 1500, None)?}));
                break;
            }
        }
        Ok(())
    }

    pub(super) fn local_first(&mut self) -> Result<(), Fail> {
        let node = self.node("work");
        if node.is_null()
            || node["status"] != "pending"
            || !self.providers.iter().any(|p| p.0 == "local")
        {
            self.set(
                "local_first_result",
                json!({"result": "skipped", "reason": "local provider unavailable"}),
            );
            return Ok(());
        }
        let history_path = self.state_root().join("local-first.json");
        let history: Value = if history_path.is_file() {
            let raw = fs::read(&history_path).map_err(|e| Fail::Runtime(e.to_string()))?;
            serde_json::from_slice(&raw).map_err(|e| Fail::Invalid(e.to_string()))?
        } else {
            json!({"attempts": 0, "successes": 0})
        };
        let attempts = history["attempts"].as_u64().unwrap_or(0);
        let successes = history["successes"].as_u64().unwrap_or(0);
        // The prior is the 5 of 11 measured single-file edit sets; a failed attempt is cheap.
        let estimate = (5 + successes) as f64 / (11 + attempts) as f64;
        let files = text_list(&node["files"]);
        let mut size = 0;
        for path in &files {
            size += string(&self.project.read(path)?["text"]).chars().count();
        }
        let verify = self.get("verify").as_array().is_some_and(|v| !v.is_empty());
        let reason = if files.len() != 1 {
            Some("needs exactly one writable file".to_owned())
        } else if !verify {
            Some("needs a verification command".to_owned())
        } else if size > 6000 {
            Some("file is too large for the local context".to_owned())
        } else if estimate < 0.4 {
            Some(format!(
                "recorded success estimate {estimate:.2} is below 0.4"
            ))
        } else {
            None
        };
        if let Some(reason) = reason {
            self.set(
                "local_first_result",
                json!({"result": "skipped", "reason": reason, "estimate": hundredths(estimate)}),
            );
            return self.save("local-skipped", json!({"reason": reason}));
        }
        let started = Instant::now();
        let mut trial = Trial {
            index: None,
            text: String::new(),
            source: serde_json::Map::new(),
            problem: None,
        };
        match self.trial(&node, &mut trial) {
            Ok(()) => {}
            Err(Fail::Provider(message) | Fail::Invalid(message)) => {
                let problem: String = message.chars().take(200).collect();
                trial.problem = Some(json!({"problem": problem}));
            }
            Err(other) => return Err(other),
        }
        let success = trial.problem.is_none();
        let history =
            json!({"attempts": attempts + 1, "successes": successes + u64::from(success)});
        atomic(&history_path, protocol::encode(&history).as_bytes())?;
        let usage = trial
            .index
            .and_then(|i| self.task.attempts[i].rest.get("usage").cloned())
            .unwrap_or_else(|| json!({}));
        let mut result = json!({
            "result": if success { "verified" } else { "escalated" },
            "seconds": hundredths(started.elapsed().as_secs_f64()),
            "usage": usage, "estimate": hundredths(estimate)});
        if let (true, Some(index)) = (success, trial.index) {
            self.set("local_first_result", result.clone());
            self.accept_worker("work", index, &trial.text, &trial.source)?;
        } else {
            if let Some(index) = trial.index {
                self.task.attempts[index].status = AttemptStatus::Failed;
                self.set_attempt(index, "failure", "insufficient_progress");
                self.set_attempt(index, "verified", false);
            }
            let problem = trial.problem.unwrap_or_default();
            result["reason"] = problem["problem"].clone();
            self.set_node("work", "diagnostics", problem);
            self.set("local_first_result", result.clone());
        }
        self.save("local-finished", json!({"result": result["result"]}))
    }
}
