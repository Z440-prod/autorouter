use crate::registry::{Catalog, Model, Preferences, State};
use crate::rpc::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const HISTORY: &str = "routes.json";
pub(crate) const DEFAULT_RESERVE: u8 = 10;
const EFFORTS: &[&str] = &[
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Level {
    Routine,
    Standard,
    Difficult,
    Extreme,
}

pub(crate) struct Demand {
    pub(crate) level: Level,
    reason: &'static str,
    pub(crate) image: bool,
    pub(crate) context_hint: u64,
}

impl Demand {
    pub(crate) fn assess(objective: &str, phase: &str, failures: u8) -> Self {
        let prompt = objective.to_lowercase();
        let words = prompt
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty());
        let words: Vec<_> = words.take(1024).collect();
        let has = |markers: &[&str]| markers.iter().any(|marker| words.contains(marker));
        let difficult = has(&[
            "architecture",
            "architect",
            "deadlock",
            "race",
            "concurrency",
            "research",
            "migration",
            "distributed",
            "invariants",
            "consistency",
        ]);
        let (level, reason) = if failures >= 3 || (difficult && failures >= 2) {
            (Level::Extreme, "repeated failures during complex work")
        } else if phase == "repair" || failures >= 2 {
            (Level::Difficult, "verification or execution failed")
        } else if matches!(phase, "summary" | "verification") {
            (Level::Routine, "bounded summary or verification phase")
        } else if phase == "investigation" && !difficult {
            (Level::Routine, "repository inspection phase")
        } else if difficult || (words.len() > 180 && phase != "implementation") {
            (
                Level::Difficult,
                "architecture, research, or broad engineering scope",
            )
        } else if words.is_empty()
            || (words.len() < 30
                && has(&[
                    "find",
                    "list",
                    "show",
                    "summarize",
                    "rename",
                    "locate",
                    "hello",
                    "exactly",
                ])
                && !has(&["implement", "design", "debug", "refactor"]))
        {
            (Level::Routine, "bounded request or new session")
        } else {
            (Level::Standard, "implementation or ambiguous scope")
        };
        Self {
            level,
            reason,
            image: false,
            context_hint: ((objective.len() as u64) / 3).saturating_add(8192),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Receipt {
    pub(crate) model: String,
    pub(crate) effort: Option<String>,
    pub(crate) level: Level,
    pub(crate) reason: String,
    pub(crate) elapsed_ms: Option<u64>,
    pub(crate) completed: Option<bool>,
}

pub(crate) fn record(state: &State, receipt: Receipt) -> Result<()> {
    let _lock = state.lock_preferences()?;
    let mut history: Vec<Receipt> = state.load(HISTORY)?.unwrap_or_default();
    history.push(receipt);
    if history.len() > 128 {
        history.drain(..history.len() - 128);
    }
    state.save(HISTORY, &history)
}

pub(crate) fn remaining(value: &Value) -> Option<f64> {
    let limits = value["rateLimitsByLimitId"]
        .get("codex")
        .unwrap_or(&value["rateLimits"]);
    ["primary", "secondary"]
        .into_iter()
        .filter_map(|window| limits[window]["usedPercent"].as_f64())
        .map(|used| (100.0 - used).clamp(0.0, 100.0))
        .reduce(f64::min)
}

fn family(model: &Model) -> u8 {
    match model.model.rsplit('-').next() {
        Some("luna") => 0,
        Some("terra") => 1,
        Some("astra") => 3,
        _ => 2,
    }
}

fn generation(model: &Model) -> [u32; 2] {
    let mut parts = model.model.split('-').nth(1).unwrap_or_default().split('.');
    std::array::from_fn(|_| {
        parts
            .next()
            .and_then(|part| part.parse().ok())
            .unwrap_or_default()
    })
}

fn history_score(history: &[Receipt], model: &Model, level: Level) -> (u64, u64) {
    let mut attempts = 0u64;
    let mut failures = 0u64;
    let mut elapsed = 0u64;
    for receipt in history
        .iter()
        .rev()
        .filter(|r| r.level == level && r.model == model.model && r.completed.is_some())
        .take(12)
    {
        attempts += 1;
        failures += u64::from(receipt.completed == Some(false));
        elapsed = elapsed.saturating_add(receipt.elapsed_ms.unwrap_or_default());
    }
    if attempts < 3 {
        (0, 0)
    } else {
        (failures * 100 / attempts, elapsed / attempts / 250)
    }
}

pub(crate) fn select(
    catalog: &Catalog,
    prefs: &Preferences,
    demand: &Demand,
    allowance: Option<f64>,
    history: &[Receipt],
    previous: Option<&Receipt>,
) -> Result<Receipt> {
    let reserve = f64::from(prefs.reserve.unwrap_or(DEFAULT_RESERVE));
    let conserve = allowance.is_some_and(|remaining| remaining <= reserve);
    let target: u8 = match demand.level {
        Level::Routine => 0,
        Level::Standard if conserve => 1,
        Level::Standard => 2,
        Level::Difficult | Level::Extreme => 3,
    };
    let candidates: Vec<_> = catalog
        .models
        .iter()
        .filter(|model| {
            (!demand.image || model.input_modalities.iter().any(|m| m == "image"))
                && model
                    .details
                    .as_ref()
                    .and_then(|d| d.effective_context_window)
                    .is_none_or(|cap| cap >= demand.context_hint)
                && (prefs.code != Some(false)
                    || model.details.as_ref().and_then(|d| d.tool_mode.as_deref())
                        != Some("code_mode_only"))
                && prefs.effort.as_deref().is_none_or(|effort| {
                    model
                        .supported_reasoning_efforts
                        .iter()
                        .any(|e| e.reasoning_effort == effort)
                })
                && prefs.speed.as_deref().is_none_or(|speed| {
                    speed == "standard"
                        || model
                            .service_tiers
                            .iter()
                            .any(|tier| tier.id == speed || tier.name.eq_ignore_ascii_case(speed))
                })
        })
        .collect();
    let rank = |model: &Model| {
        let group = family(model);
        let distance = group.abs_diff(target);
        // Falling below a required capability tier costs more than using a stronger model.
        let distance = if group < target && !conserve {
            distance * 2
        } else {
            distance
        };
        (
            distance,
            history_score(history, model, demand.level),
            std::cmp::Reverse(generation(model)),
            !model.is_default,
        )
    };
    let selected = candidates
        .iter()
        .copied()
        .min_by_key(|m| rank(m))
        .ok_or("No advertised model satisfies the task and current overrides")?;
    let retained = previous
        .filter(|r| r.level == demand.level && r.completed != Some(false))
        .and_then(|r| candidates.iter().copied().find(|m| m.model == r.model))
        .filter(|m| {
            rank(m).0 == rank(selected).0 && rank(m).1.0 <= rank(selected).1.0.saturating_add(20)
        });
    let model = retained.unwrap_or(selected);
    let effort_rank: usize = match demand.level {
        Level::Routine => 2,
        Level::Standard => 3,
        Level::Difficult => 4,
        Level::Extreme => EFFORTS.len() - 1,
    };
    let effort = prefs.effort.clone().or_else(|| {
        model
            .supported_reasoning_efforts
            .iter()
            .filter_map(|e| {
                EFFORTS
                    .iter()
                    .position(|v| *v == e.reasoning_effort)
                    .map(|pos| (pos, e))
            })
            .min_by_key(|(pos, _)| pos.abs_diff(effort_rank))
            .map(|(_, e)| e.reasoning_effort.clone())
    });
    let policy = if retained.is_some() {
        "retained the working model"
    } else if conserve && target < 3 {
        "protected the subscription reserve"
    } else {
        "matched advertised capabilities"
    };
    Ok(Receipt {
        model: model.model.clone(),
        effort,
        level: demand.level,
        reason: format!("{} · {policy}", demand.reason),
        elapsed_ms: None,
        completed: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_distinguishes_inspection_architecture_and_repair() {
        assert_eq!(
            Demand::assess("Find the setting in config.toml", "", 0).level,
            Level::Routine
        );
        assert_eq!(
            Demand::assess("Design the architecture for crash recovery", "", 0).level,
            Level::Difficult
        );
        assert_eq!(Demand::assess("Continue", "", 2).level, Level::Difficult);
        assert_eq!(
            Demand::assess("Summarize the architecture", "summary", 0).level,
            Level::Routine
        );
    }
}
