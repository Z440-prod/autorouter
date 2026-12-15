//! What did the operator mean? Decided before any engineering task is scheduled, deterministically
//! and conservatively: only text that clearly asks for work reaches a frontier provider. Ported
//! from `fusion_intent.py`.

use autorouter_core::task::{Task, TaskStatus, totals};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

const CHANGE: &str = "fix|implement|add|create|build|write|refactor|remove|delete|rename|update|upgrade|migrate|port|optimi[sz]e|improve|resume|continue|finish|complete|prepare|make|integrate|replace|support|harden|debug|resolve|repair|extend|convert|document|move|split|merge|bump|wire|enable|disable|rewrite|reduce|increase|apply|change|modify|adjust|develop|format|reformat|lint";
const LOOK: &str = "inspect|investigate|analy[sz]e|review|audit|explain|find|check|run|search|list|diagnose|summari[sz]e|identify|examine|execute|verify|test|compare|trace|profile|measure|report|show|give|tell|describe|discover|read|look";

macro_rules! pattern {
    ($name:ident, $text:expr) => {
        static $name: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(&$text).expect("valid pattern"));
    };
}
pattern!(
    POLITE,
    r"^(?:(?:hey|hi|ok|okay|so|now|also|then|and|please|pls|kindly|just|go ahead and|(?:can|could|would|will) (?:you|u)|i (?:want|need|would like) you to|i'd like you to|let'?s)[ ,]+)+"
);
pattern!(
    QUESTION,
    r"^(?:what|whats|why|how|hows|is|isnt|are|am|did|didnt|does|do|was|were|where|when|which|who|has|have|had|can|could|should|would|will|any|so what)\b"
);
pattern!(
    REWRITES,
    r"^(?:run|execute|apply)\b.*(?:\b(?:formatter|autoformat\w*|rustfmt|black|prettier|gofmt|codemod)\b|(?:^|\s)--fix\b)"
);
pattern!(
    STATUS,
    r"\b(?:happening|going on|status|progress|stuck|frozen|hanging|still (?:running|working|there|going)|(?:are|is) (?:you|it|this) (?:done|finished|working|running|alive)|done yet|finished yet|how long|how far|eta|update me|any updates?|what are you doing|what(?:'s| is)? (?:it|this) doing|you there|what now|whats up|what's up|waiting (?:for|on))\b"
);
pattern!(
    RESULTS,
    r"\b(?:results?|outcome|tests? (?:pass|passed|fail|failed)|did (?:it|they|the|you|that)|pass(?:ed)?|fail(?:ed|ure)?|errors?|blockers?|what (?:changed|happened|did)|changes? (?:did|were)|diff|tokens?|cost|spent|usage|budget|branch|(?:last|previous|latest) (?:task|run)|summary|report|so far|why (?:did|was) it)\b"
);
pattern!(
    CLARIFY,
    r"\b(?:what (?:do|did) you mean|what does (?:that|this|it) mean|which (?:one|file|task)|i don'?t understand|can you clarify|confused|how (?:do|can) i|what can you do|help me understand|what is (?:a |an |the )?(?:/\w+|fusion|autorouter|diagnostic|toolchain|checkpoint))\b"
);
pattern!(
    CHAT,
    r"^(?:hi|hello|hey|yo|thanks?|thank you|thx|ty|cool|nice|great|good|awesome|perfect|ok|okay|k|yes|no|yep|nope|sure|alright|got it|i see|lol|hmm+|wow|bye|good (?:morning|evening|night|job|work))(?: (?:there|you|so much|a lot|thanks))*$"
);
pattern!(VERB, format!(r"^(?:({CHANGE})|({LOOK}))\b\s*(.*)"));
pattern!(LATER, format!(r"^(?:then )?(?:{CHANGE})\b\s*(.*)"));
pattern!(
    FILLER,
    r"\b(?:it|that|this|them|again|please|now|me|us|on|the)\b"
);
pattern!(BLANK, r"\s+");
pattern!(WORDS, r"\b(?:and then|then|and)\b");
pattern!(AFTER, r"^after that,? ");
pattern!(
    ABOUT,
    r"^(?:show|tell|give|check|report|list|summari[sz]e|explain)\b(?: me| us)?(?: the| your| a| any)?(?: current| last| latest| previous)? (?:status|progress|results?|diff|errors?|usage|tokens?|summary|report|blockers?|what|(?:task|run)\b)"
);
pattern!(WHO, r"^(?:how are you|who are you|what are you)\b");

fn normalize(text: &str) -> String {
    let lower = text.to_lowercase().replace('’', "'");
    BLANK
        .replace_all(&lower, " ")
        .trim_matches([' ', '\t', '.', '!', '?', ',', ';', ':'])
        .to_owned()
}

/// Splits after sentence punctuation that whitespace follows, and at line breaks.
fn sentences<'a>(raw: &'a str, punctuation: &[char]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut previous = None;
    let characters: Vec<(usize, char)> = raw.char_indices().collect();
    let mut index = 0;
    while index < characters.len() {
        let (at, c) = characters[index];
        let after_punctuation = previous.is_some_and(|p| punctuation.contains(&p));
        if c == '\n' || (c.is_whitespace() && after_punctuation) {
            out.push(&raw[start..at]);
            while index < characters.len()
                && (characters[index].1 == '\n'
                    || (after_punctuation && characters[index].1.is_whitespace()))
            {
                index += 1;
            }
            start = characters.get(index).map_or(raw.len(), |c| c.0);
            previous = None;
            continue;
        }
        previous = Some(c);
        index += 1;
    }
    out.push(&raw[start..]);
    out
}

fn names_work(rest: &str) -> bool {
    !FILLER.replace_all(rest, "").trim().is_empty()
}

/// command | status | results | clarification | conversation | investigation | engineering |
/// ambiguous
pub fn classify(text: &str) -> &'static str {
    let raw = text.trim();
    static PATH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/\w+/").expect("valid pattern"));
    if raw.starts_with('/') && !raw.contains('\n') && !PATH.is_match(raw) {
        return "command";
    }
    let plain = normalize(raw);
    if plain.is_empty() || CHAT.is_match(&plain) {
        return "conversation";
    }
    let strip = |s: &str| POLITE.replace(s, "").into_owned();
    let (mut change, mut look) = (false, false);
    // Judge each sentence: "It crashes on empty input. Fix it." contains an instruction.
    let parts = sentences(raw, &['.', '!', '?', ';', ':']);
    let parts = parts.iter().flat_map(|p| WORDS.split(p));
    for sentence in parts.map(normalize).filter(|s| !s.is_empty()) {
        let body = strip(&sentence);
        let Some(found) = VERB.captures(&body) else {
            continue;
        };
        // A bare "fix it" names no work: it needs a question back, not a task.
        if !names_work(&found[3]) {
            continue;
        }
        change |= found.get(1).is_some() || REWRITES.is_match(&body);
        look |= found.get(2).is_some();
    }
    // "What happened? Fix the test." The later instruction must not be swallowed by the question.
    let later = sentences(raw, &['.', '!', '?']);
    if later.iter().skip(1).any(|part| {
        let part = normalize(part);
        let part = strip(&AFTER.replace(&part, ""));
        LATER.captures(&part).is_some_and(|m| names_work(&m[1]))
    }) {
        return "engineering";
    }
    let first = strip(&plain);
    let short = plain.split_whitespace().count() <= 25;
    let question = QUESTION.is_match(&first) || (raw.ends_with('?') && !(change || look));
    // "show me the status": reading what AutoRouter already knows.
    let about_state = short && !change && ABOUT.is_match(&first);
    if short && (about_state || question || !(change || look)) {
        if CLARIFY.is_match(&plain) {
            return "clarification";
        }
        if STATUS.is_match(&plain) {
            return "status";
        }
        if RESULTS.is_match(&plain) {
            return "results";
        }
    }
    let asked_only = question && short && !POLITE.is_match(&plain);
    if change && !asked_only {
        return "engineering";
    }
    if look && !asked_only {
        return "investigation";
    }
    if WHO.is_match(&plain) {
        return "conversation";
    }
    "ambiguous"
}

fn head(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

fn describe(task: &Task, live: bool, steps: &[String], detail: bool, now: f64) -> String {
    let rest = |key: &str| task.rest.get(key).unwrap_or(&Value::Null);
    let text = |value: &Value| value.as_str().unwrap_or("").to_owned();
    let objective = text(rest("objective"));
    let first = objective
        .trim()
        .lines()
        .next()
        .map_or_else(|| "verification".to_owned(), |line| head(line, 100));
    let mut status = task.status.as_str().to_owned();
    if task.status == TaskStatus::Running && !live {
        status = "recorded as running, but no process is working on it".into();
    }
    let mut lines = vec![
        format!("Task {}: {status} · {}", task.id, text(rest("strategy"))),
        format!("Objective: {first}"),
    ];
    for (name, node) in &task.nodes {
        let provider = text(&node["provider"]);
        let by = if provider.is_empty() {
            String::new()
        } else {
            format!(" ({provider})")
        };
        lines.push(format!("  {name}: {}{by}", text(&node["status"])));
    }
    let active: Vec<String> = task
        .attempts
        .iter()
        .filter(|a| a.status.as_str() == "active")
        .map(|a| {
            format!(
                "{} {} on {}",
                a.provider,
                a.rest.get("model").and_then(Value::as_str).unwrap_or(""),
                a.rest.get("node").and_then(Value::as_str).unwrap_or("")
            )
        })
        .collect();
    if live && !active.is_empty() {
        lines.push(format!("Active now: {}", active.join(", ")));
        lines.push("Tokens for the active call are recorded when it returns.".into());
    }
    if task.attempts.is_empty() {
        lines.push("Reported tokens: No provider calls.".into());
    } else {
        let usage = totals(task.attempts.iter())["reported_tokens"].clone();
        let parts: Vec<String> = ["uncached", "cached", "output"]
            .iter()
            .map(|k| match usage[*k].as_u64() {
                Some(n) => format!("{k} {n}"),
                None => format!("{k} unknown"),
            })
            .collect();
        lines.push(format!("Reported tokens: {}", parts.join(", ")));
    }
    if let Some(updated) = rest("updated").as_f64() {
        lines.push(format!(
            "Last update {} s ago.",
            (now - updated).max(0.0) as u64
        ));
    }
    let strings = |value: &Value| {
        value
            .as_array()
            .into_iter()
            .flatten()
            .map(text)
            .collect::<Vec<_>>()
    };
    for check in rest("verification").as_array().into_iter().flatten() {
        let verdict = if check["passed"] == true {
            "PASS"
        } else {
            "FAIL"
        };
        lines.push(format!(
            "{verdict} {} (exit {})",
            strings(&check["argv"]).join(" "),
            check["exit_code"]
        ));
    }
    let error = text(rest("error"));
    if !error.is_empty() {
        lines.push(format!("Stopped: {}", head(&error, 500)));
    }
    if detail {
        for (name, node) in &task.nodes {
            let summary = text(&node["handoff"]["summary"]);
            if !summary.is_empty() {
                lines.push(format!("{name} reported: {}", head(&summary, 1500)));
            }
        }
        let branch = text(rest("branch"));
        if !branch.is_empty() {
            lines.push(format!("Branch: {branch}"));
        }
        if !rest("integration").is_null() {
            let mut changed = strings(&rest("integration")["changed"]);
            changed.truncate(20);
            lines.push(format!("Changed: {}", changed.join(", ")));
        }
    }
    lines.extend(steps.iter().map(|s| format!("Next: {s}")));
    lines.join("\n")
}

/// The latest engineering task as this repository records it.
pub fn task_report(
    mut tasks: Vec<Task>,
    detail: bool,
    live: impl Fn(&Task) -> bool,
    now: f64,
) -> String {
    let stamp = |task: &Task| {
        ["updated", "created"]
            .iter()
            .find_map(|k| {
                task.rest
                    .get(*k)
                    .and_then(Value::as_f64)
                    .filter(|v| *v != 0.0)
            })
            .unwrap_or(0.0)
    };
    tasks.sort_by(|a, b| stamp(b).total_cmp(&stamp(a)));
    tasks.truncate(10);
    if tasks.is_empty() {
        return "No task has run in this repository yet.".into();
    }
    let objective = |task: &Task| {
        task.rest
            .get("objective")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let (real, stray): (Vec<&Task>, Vec<&Task>) = tasks.iter().partition(|t| {
        let text = objective(t);
        text.trim().is_empty()
            || !["status", "results", "clarification", "conversation"].contains(&classify(&text))
    });
    let notes: Vec<String> = stray
        .iter()
        .filter(|t| {
            matches!(
                t.status,
                TaskStatus::Paused | TaskStatus::Failed | TaskStatus::Running
            )
        })
        .take(2)
        .map(|t| {
            let shown = head(&objective(t), 40);
            format!(
                "Task {} was started from the message '{shown}'. It is not an engineering task; \
                 leave it unresumed.",
                t.id
            )
        })
        .collect();
    if real.is_empty() {
        return if notes.is_empty() {
            "No engineering task has run in this repository yet.".into()
        } else {
            notes.join("\n")
        };
    }
    let running = real.iter().find(|t| live(t)).copied();
    let chosen = running.unwrap_or(real[0]);
    let steps = if running.is_some() {
        Vec::new()
    } else {
        chosen.recovery()
    };
    let mut out = vec![describe(chosen, running.is_some(), &steps, detail, now)];
    out.extend(notes);
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_clear_requests_for_work_are_scheduled() {
        for (text, kind) in [
            ("Fix the failing test.", "engineering"),
            ("inspect the parser", "investigation"),
            ("What happened? Fix the test.", "engineering"),
            ("run the tests with --fix", "engineering"),
            ("fix it", "ambiguous"),
            ("thanks a lot", "conversation"),
            ("is it done yet?", "status"),
            ("did the tests pass?", "results"),
            ("/status", "command"),
            ("what do you mean", "clarification"),
        ] {
            assert_eq!(classify(text), kind, "{text}");
        }
    }
}
