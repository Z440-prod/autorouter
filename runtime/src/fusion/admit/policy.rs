//! Deterministic routing decisions made before any inference: task classification, the operator's
//! routing policy, read-only and diagnostic detection, strategy selection and checkpoint
//! compatibility. Ported from `fusion_policy.py`, `fusion_plan.py` and `fusion_preflight.py`.

use crate::fusion::Fail;
use autorouter_core::task::{Task, TaskStatus};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::{collections::BTreeSet, io::Read, path::Path, sync::LazyLock};

pub const ORCHESTRATION: u64 = 2;

const CATEGORIES: [(&str, &str); 18] = [
    ("architecture", r"architect|design"),
    ("implementation", r"implement|feature|add"),
    ("bugfix", r"bug|fix|regression"),
    ("debugging", r"debug|diagnose|trace"),
    ("rust", r"rust|cargo|\.rs\b"),
    ("python", r"python|pytest|\.py\b"),
    ("frontend", r"frontend|react|css|tsx|ui"),
    ("backend", r"backend|database|api|server"),
    (
        "security",
        r"security|credential|authentication|authorization|permissions|sandbox",
    ),
    (
        "performance",
        r"performance|latency|memory|profile|optimiz\w*",
    ),
    ("documentation", r"documentation|readme|docs"),
    ("comprehension", r"understand|explain|comprehension"),
    ("ci", r"ci|cd|pipeline|workflow"),
    ("testing", r"tests?|testing|coverage|assert\w*"),
    ("research", r"research|evidence|benchmark"),
    (
        "infrastructure",
        r"infrastructure|terraform|kubernetes|deploy\w*",
    ),
    ("refactoring", r"refactor\w*|restructure"),
    ("terminal", r"terminal|shell|cli"),
];

static PATTERNS: LazyLock<Vec<(&str, Regex)>> = LazyLock::new(|| {
    CATEGORIES
        .iter()
        .map(|(name, pattern)| {
            let pattern = format!(r"\b(?:{pattern})\b");
            (*name, Regex::new(&pattern).expect("valid pattern"))
        })
        .collect()
});

pub fn categories() -> Vec<&'static str> {
    let mut names: Vec<&str> = CATEGORIES.iter().map(|c| c.0).collect();
    names.sort_unstable();
    names
}

pub fn risky(labels: &[String]) -> bool {
    labels
        .iter()
        .any(|l| ["security", "architecture", "infrastructure"].contains(&l.as_str()))
}

pub struct Profile {
    pub labels: Vec<String>,
    pub difficulty: &'static str,
    pub risk: &'static str,
    /// What a local model added to the labels, if anything.
    pub assist: Option<String>,
}

impl Profile {
    pub fn json(&self) -> Value {
        let mut value =
            json!({"labels": self.labels, "difficulty": self.difficulty, "risk": self.risk});
        if let Some(added) = &self.assist {
            value["assist"] = json!({"classify": format!("local model added {added}")});
        }
        value
    }
}

fn suffix(path: &str) -> &str {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
}

pub fn classify(objective: &str, files: &[String]) -> Profile {
    let text = format!("{objective} {}", files.join(" ")).to_lowercase();
    let mut labels: Vec<String> = PATTERNS
        .iter()
        .filter(|(_, pattern)| pattern.is_match(&text))
        .map(|(name, _)| (*name).to_owned())
        .collect();
    for (extension, category) in [
        ("rs", "rust"),
        ("py", "python"),
        ("md", "documentation"),
        ("tsx", "frontend"),
        ("css", "frontend"),
    ] {
        if files.iter().any(|f| suffix(f) == extension) && !labels.iter().any(|l| l == category) {
            labels.push(category.into());
        }
    }
    if labels.is_empty() {
        labels.push(
            if files.is_empty() {
                "comprehension"
            } else {
                "implementation"
            }
            .into(),
        );
    }
    labels.sort();
    let risk = risky(&labels);
    Profile {
        difficulty: if risk || files.len() >= 5 {
            "high"
        } else if files.len() > 1 {
            "medium"
        } else {
            "low"
        },
        risk: if risk { "high" } else { "ordinary" },
        labels,
        assist: None,
    }
}

const POLICY_FIELDS: [&str; 6] = [
    "phase_calls",
    "verification_seconds",
    "strategy_utility",
    "review_prior",
    "provider_prior",
    "phase_tokens",
];

/// The operator's routing policy file, or an empty policy.
pub fn load_policy(path: Option<&str>) -> Result<Map<String, Value>, Fail> {
    let Some(path) = path else {
        return Ok(Map::new());
    };
    let invalid = |message: String| Fail::Invalid(message);
    let mut raw = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(16_001).read_to_end(&mut raw))
        .map_err(|e| Fail::Runtime(format!("{e}: '{path}'")))?;
    if raw.len() > 16_000 {
        return Err(invalid("Routing policy exceeds 16,000 bytes".into()));
    }
    let data: Value = serde_json::from_slice(&raw).map_err(|e| invalid(e.to_string()))?;
    let Value::Object(data) = data else {
        return Err(invalid("Unknown routing policy field".into()));
    };
    if data.keys().any(|k| !POLICY_FIELDS.contains(&k.as_str())) {
        return Err(invalid("Unknown routing policy field".into()));
    }
    for field in [
        "phase_calls",
        "phase_tokens",
        "strategy_utility",
        "review_prior",
        "provider_prior",
    ] {
        let Some(entries) = data.get(field) else {
            continue;
        };
        let entries = entries
            .as_object()
            .ok_or_else(|| invalid(format!("{field} must be an object")))?;
        for (key, value) in entries {
            if field.starts_with("phase_") {
                let limit = if field == "phase_calls" { 16 } else { 200_000 };
                if !["planning", "implementation", "review", "repair"].contains(&key.as_str())
                    || !value.as_i64().is_some_and(|v| (0..=limit).contains(&v))
                {
                    return Err(invalid(format!("Invalid phase budget {key}")));
                }
            } else if !value.as_f64().is_some_and(|v| (-1.0..=1.0).contains(&v)) {
                return Err(invalid(format!("Invalid {field} preference")));
            }
        }
    }
    let seconds = data.get("verification_seconds");
    if !seconds.is_none_or(|s| s.as_i64().is_some_and(|s| (1..=3600).contains(&s))) {
        return Err(invalid("Invalid verification_seconds".into()));
    }
    Ok(data)
}

/// Whether independent groups justify concurrent workers, and why.
fn parallel_decision(
    groups: usize,
    providers: usize,
    mode: &str,
    profile: &Profile,
    size: usize,
) -> (bool, String) {
    let refused = |reason: &str| (false, reason.to_owned());
    if groups < 2 {
        return refused(
            "files are import-coupled or a single group: one worker avoids coordination cost",
        );
    }
    if providers < 2 {
        return refused("only one automatic provider is available");
    }
    if mode == "eco" {
        return refused("eco never adds coordination calls");
    }
    let heavy = profile.difficulty != "low" || groups >= 3 || size > 20_000;
    if mode == "auto" && !heavy {
        return refused(
            "independent groups exist but the task is small; coordination would cost more than it saves",
        );
    }
    (
        true,
        format!("{groups} import-independent groups across {providers} providers"),
    )
}

pub struct Choice<'a> {
    pub mode: &'a str,
    pub explicit: Option<&'a str>,
    pub collaboration: bool,
    pub files: usize,
    pub graph: bool,
    pub providers: usize,
    pub policy: &'a Map<String, Value>,
    pub calls: u64,
    pub tokens: u64,
    pub output: u64,
    pub groups: Option<usize>,
    pub size: usize,
}

fn round4(value: f64) -> f64 {
    format!("{value:.4}").parse().unwrap_or(value)
}

/// The strategy and the recorded rationale for it.
pub fn select_strategy(c: &Choice, profile: &Profile) -> (String, Map<String, Value>) {
    let source = |text: &str| Map::from_iter([("source".to_owned(), json!(text))]);
    if let Some(explicit) = c.explicit {
        return (explicit.to_owned(), source("operator pin"));
    }
    let split = if c.mode == "turbo" {
        "parallel"
    } else {
        "delegated"
    };
    if c.graph {
        return (split.into(), source("operator graph"));
    }
    if c.collaboration && c.providers >= 2 {
        if c.files == 0 {
            return ("consensus".into(), source("operator collaboration"));
        }
        if c.files > 1 {
            return (split.into(), source("operator collaboration"));
        }
    }
    // name, success prior, calls, latency steps, coordination risk
    let mut scores = vec![("single", 0.75, 1_u64, 1.0, 0.0)];
    let check = c
        .groups
        .map(|groups| parallel_decision(groups, c.providers, c.mode, profile, c.size));
    let allowed = check.as_ref().is_none_or(|c| c.0);
    if allowed && c.providers >= 2 && c.files > 1 && ["auto", "turbo", "deep"].contains(&c.mode) {
        let prior = if c.mode == "turbo" { 0.80 } else { 0.75 };
        scores.push(("parallel", prior, 3, 1.7, 0.03));
    }
    if c.providers >= 2 && c.mode == "deep" && c.files == 0 {
        let prior = if profile.risk == "high" { 0.80 } else { 0.75 };
        scores.push(("consensus", prior, 2, 1.0, 0.02));
    }
    let mut hypotheses = Map::new();
    let mut best: Option<(&str, f64)> = None;
    for (name, prior, calls, latency, risk) in scores {
        let reservation = calls * c.output;
        let preference = c
            .policy
            .get("strategy_utility")
            .and_then(|p| p[name].as_f64())
            .unwrap_or(0.0);
        let utility = round4(
            prior - 0.035 * (calls as f64 - 1.0) - 0.02 * (latency - 1.0) - risk + preference,
        );
        hypotheses.insert(
            name.into(),
            json!({"success_prior": prior, "calls": calls, "latency_steps": latency,
                   "coordination_risk": risk, "allowance": null, "cost": null,
                   "token_reservation": reservation, "utility": utility}),
        );
        // `max` keeps the first of equal candidates.
        if calls <= c.calls && reservation <= c.tokens && best.is_none_or(|b| utility > b.1) {
            best = Some((name, utility));
        }
    }
    let mut rationale = source("deterministic expected utility");
    rationale.insert("hypotheses".into(), Value::Object(hypotheses));
    if let Some((_, reason)) = check {
        rationale.insert("parallel_check".into(), reason.into());
    }
    (best.map_or("single", |b| b.0).to_owned(), rationale)
}

macro_rules! pattern {
    ($name:ident, $text:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($text).expect("valid pattern"));
    };
}
// Only an unqualified prohibition counts: "do not modify files outside src" does not. What may
// follow the prohibited noun was a look-ahead in Python; here it is simply consumed.
pattern!(
    PROHIBITS,
    r"(?i)\b(?:do not|don't|never|must not|without)\s+(?:modify|modifying|change|changing|edit|editing|alter|altering|touch|touching|write|writing)\s+(?:to\s+)?(?:any\s+|the\s+|existing\s+)?(?:source(?:\s+code|\s+files)?|code(?:base)?|files|repository|anything)(?:\s*(?:[.;,!\n)]|$|\band\b|\bor\b))|\bread[- ]only (?:task|diagnostic|investigation|analysis|run|mode)\b|\bno (?:source|code) changes\b"
);
pattern!(
    MECHANICAL,
    r"(?i)\b(?:tests?|toolchains?|git status|dependenc\w*)\b"
);
pattern!(
    JUDGEMENT,
    r"(?i)\b(?:explain|review|analy[sz]\w*|why|architect\w*|design|audit|recommend\w*|propose|plan|root cause|summari[sz]e)\b"
);
pattern!(CLAUDE, r"(?i)\bclaude\b");
pattern!(
    WITHOUT_CLAUDE,
    r"(?i)\b(?:without|no|not use|don't use)\s+claude\b"
);

pub fn prohibits(objective: &str) -> bool {
    PROHIBITS.is_match(objective)
}

/// `(read_only, diagnostic)`. A diagnostic is answered by tools alone: no frontier call at all.
pub fn intent(objective: &str, read_only: bool, diagnostic: &str, shaped: bool) -> (bool, bool) {
    let read_only = read_only || diagnostic == "on" || prohibits(objective);
    let wanted = diagnostic == "on"
        || (diagnostic == "auto"
            && read_only
            && MECHANICAL.is_match(objective)
            && !JUDGEMENT.is_match(objective));
    (read_only, wanted && !objective.is_empty() && !shaped)
}

pub fn asks_for_claude(objective: &str) -> bool {
    CLAUDE.is_match(objective) && !WITHOUT_CLAUDE.is_match(objective)
}

fn text<'a>(task: &'a Task, key: &str) -> &'a str {
    task.rest.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Refuses to resume a checkpoint made by older orchestration, unless asked to migrate it.
pub fn require_compatible(task: &mut Task, migrate: bool) -> Result<(), Fail> {
    let done = matches!(
        task.status,
        TaskStatus::Verified | TaskStatus::Reported | TaskStatus::Superseded
    );
    if task.rest.get("orchestration").and_then(Value::as_u64) == Some(ORCHESTRATION) || done {
        return Ok(());
    }
    let empty = |key: &str| {
        task.rest
            .get(key)
            .is_none_or(|v| v.is_null() || v.as_array().is_some_and(Vec::is_empty))
    };
    let strategy = text(task, "strategy");
    let obsolete = if strategy == "single"
        && empty("files")
        && empty("graph")
        && !task.rest.contains_key("agent_allowed")
    {
        Some("its one-shot strategy sends no repository context")
    } else if strategy == "agentic" && prohibits(text(task, "objective")) {
        Some("it planned an implementation phase for an objective that prohibits source changes")
    } else {
        None
    };
    let harness = task
        .rest
        .get("harness")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let mut reason = format!("created by AutoRouter {harness} with older orchestration");
    if let Some(obsolete) = obsolete {
        reason.push_str(&format!("; {obsolete}"));
    }
    let id = &task.id;
    if migrate {
        if obsolete.is_some() {
            return Err(Fail::Invalid(format!(
                "Task {id} cannot be migrated ({reason}). Use `/restart {id}` (CLI: `autorouter run --resume {id} --restart`)."
            )));
        }
        let harness = task.rest.get("harness").cloned().unwrap_or_default();
        task.rest.insert("migrated_from".into(), harness);
        task.rest
            .insert("orchestration".into(), ORCHESTRATION.into());
        // Keep exactly the strategy the checkpoint already has.
        task.rest.entry("agent_allowed").or_insert(false.into());
        task.rest.entry("repos").or_insert_with(|| json!({}));
        return Ok(());
    }
    let (keep, flag) = if obsolete.is_none() {
        (
            format!(", or `/migrate {id}` keeps its checkpoint"),
            " or --migrate",
        )
    } else {
        (String::new(), "")
    };
    Err(Fail::Invalid(format!(
        "Task {id} was not resumed: {reason}. `/restart {id}` starts a fresh task with the same objective{keep} (CLI: `autorouter run --resume {id} --restart`{flag})."
    )))
}

/// Unique, order-preserving.
pub fn unique(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    items
        .into_iter()
        .filter(|i| seen.insert(i.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prohibitions_and_diagnostics_are_detected() {
        assert!(prohibits("Run the tests. Do not modify any source code."));
        assert!(!prohibits("do not modify files outside src"));
        assert_eq!(
            intent("run the tests, no code changes", false, "auto", false),
            (true, true)
        );
        assert_eq!(
            intent("review the tests, no code changes", false, "auto", false),
            (true, false)
        );
        assert!(asks_for_claude("ask Claude") && !asks_for_claude("without claude"));
    }
}
