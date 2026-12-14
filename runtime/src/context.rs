//! Delivery of the context-first policy and the `autorouter context` command.
//!
//! Each conversation receives the policy once. Engine sessions load it from the global
//! instruction file; the runtime adds it only where that file cannot reach.

use crate::routing::{Demand, Level};
use autorouter_core::context::{self as policy, POLICY, VERSION};
use autorouter_core::validity;
use serde_json::{Map, Value, json};
use std::{
    env, fs,
    io::{IsTerminal, Read, Write},
    path::{Path, PathBuf},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const HOOK: &str = "context hook pre-compact";
const PROMPT_HOOK: &str = "context hook user-prompt";
/// The one hook of ours on each Claude Code event.
const HOOKS: [(&str, &str); 2] = [("PreCompact", HOOK), ("UserPromptSubmit", PROMPT_HOOK)];
/// Claude Code uses a PreCompact hook's output as instructions for the compaction summary.
const COMPACTION: &str = "Keep in the summary: the user's objective, their stated constraints and \
    corrections, the acceptance criteria and how each is verified, decisions taken, approaches that \
    failed, verified findings with file locations, and pending work. Mark assumptions as assumptions.";

fn variable(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn home() -> Result<PathBuf> {
    variable("HOME").ok_or_else(|| "HOME is not set".into())
}

fn state_root() -> Result<PathBuf> {
    Ok(match variable("AUTOROUTER_HOME") {
        Some(path) => path,
        None => home()?.join(".local/state/autorouter"),
    })
}

fn codex_home() -> Result<PathBuf> {
    Ok(match variable("CODEX_HOME") {
        Some(path) => path,
        None => home()?.join(".codex"),
    })
}

fn claude_home() -> Result<PathBuf> {
    Ok(match variable("CLAUDE_CONFIG_DIR") {
        Some(path) => path,
        None => home()?.join(".claude"),
    })
}

/// The global instruction file Codex actually reads: a non-empty override wins.
fn codex_file() -> Result<PathBuf> {
    let directory = codex_home()?;
    let preferred = directory.join("AGENTS.override.md");
    let used = fs::read_to_string(&preferred).is_ok_and(|t| !t.trim().is_empty());
    Ok(if used {
        preferred
    } else {
        directory.join("AGENTS.md")
    })
}

fn claude_file() -> Result<PathBuf> {
    Ok(claude_home()?.join("CLAUDE.md"))
}

fn loaded(file: Result<PathBuf>) -> bool {
    file.and_then(|path| Ok(fs::read_to_string(path)?))
        .is_ok_and(|text| policy::current(&text))
}

/// On unless the operator switched it off.
pub fn enabled() -> bool {
    if env::var("AUTOROUTER_CONTEXT").is_ok_and(|v| v == "0" || v == "off") {
        return false;
    }
    let saved = state_root()
        .ok()
        .and_then(|root| fs::read(root.join("context.json")).ok())
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok());
    saved.is_none_or(|v| v["enabled"] != false)
}

/// How much process a task justifies, decided without any inference.
pub fn depth(objective: &str) -> &'static str {
    match Demand::assess(objective, "", 0).level {
        Level::Routine => "quick",
        Level::Standard => "standard",
        Level::Difficult | Level::Extreme => "deep",
    }
}

/// A `-c` value for a new engine session whose instruction file does not carry the policy.
/// The operator's own developer instructions are never replaced.
pub fn launch_override(config: &Value) -> Option<String> {
    (enabled() && !loaded(codex_file()) && config["developer_instructions"].is_null())
        .then(|| format!("developer_instructions={}", json!(POLICY)))
}

/// The policy for one provider conversation, or nothing when it already has it.
pub(crate) fn prompt_policy(provider: &str, resumed: bool) -> Option<&'static str> {
    let has_file = provider == "openai" && loaded(codex_file());
    (enabled() && !resumed && !has_file).then_some(POLICY)
}

/// What a session that claims work is given: the text, or just the version it already loads.
pub(crate) fn claim_policy() -> Option<Value> {
    enabled().then(|| {
        if loaded(claude_file()) {
            json!({"version": VERSION, "loaded_from": "your user-level CLAUDE.md"})
        } else {
            json!({"version": VERSION, "text": POLICY})
        }
    })
}

fn skill_file() -> Result<PathBuf> {
    Ok(claude_home()?.join("skills/context-engineering/SKILL.md"))
}

const SKILL: &str = include_str!("context_skill.md");

/// Replaces a file in one step, keeping a copy of what was there.
fn replace(path: &Path, text: Option<&str>, backup: &Path) -> Result<()> {
    if path.exists() {
        fs::create_dir_all(backup)?;
        let flat = path
            .to_string_lossy()
            .trim_start_matches('/')
            .replace('/', "__");
        fs::copy(path, backup.join(flat))?;
    }
    let Some(text) = text else {
        if path.exists() {
            fs::remove_file(path)?;
        }
        return Ok(());
    };
    // A symlinked instruction file is followed, so the link survives.
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let directory = target.parent().ok_or("No parent directory")?;
    fs::create_dir_all(directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(text.as_bytes())?;
    if let Ok(meta) = fs::metadata(&target) {
        file.as_file().set_permissions(meta.permissions())?;
    }
    file.as_file().sync_all()?;
    file.persist(&target)?;
    Ok(())
}

fn read_text(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("Cannot read {}: {e}", path.display()).into()),
    }
}

/// The settings with our one hook added or removed; every other entry is left as it was.
fn hooked(text: &str, install: bool) -> Result<Option<String>> {
    let mut settings: Value = if text.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(text).map_err(|_| "Claude settings.json is not valid JSON")?
    };
    let root = settings
        .as_object_mut()
        .ok_or("Claude settings.json is not an object")?;
    let hooks = root
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("Claude hooks are not an object")?;
    let mut changed = false;
    for (event, suffix) in HOOKS {
        let ours = |group: &Value| {
            group["hooks"].as_array().is_some_and(|hooks| {
                hooks
                    .iter()
                    .any(|h| h["command"].as_str().is_some_and(|c| c.ends_with(suffix)))
            })
        };
        let found = hooks
            .get(event)
            .and_then(Value::as_array)
            .is_some_and(|groups| groups.iter().any(ours));
        if found == install {
            continue;
        }
        let groups = hooks
            .entry(event)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or("A Claude hook event is not a list")?;
        if install {
            let command = format!(
                "{} {suffix}",
                home()?.join(".local/bin/autorouter").display()
            );
            groups.push(json!({"hooks": [{"type": "command", "command": command, "timeout": 5}]}));
        } else {
            groups.retain(|g| !ours(g));
            if groups.is_empty() {
                hooks.shift_remove(event);
            }
        }
        changed = true;
    }
    if !changed {
        return Ok(None);
    }
    Ok(Some(format!(
        "{}\n",
        serde_json::to_string_pretty(&settings)?
    )))
}

fn install(adding: bool) -> Result<Value> {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    let backup = state_root()?.join(format!("context-backups/{stamp}"));
    let settings = claude_home()?.join("settings.json");
    // Everything is computed before anything is written, so a damaged file changes nothing.
    let mut writes: Vec<(PathBuf, Option<String>)> = Vec::new();
    for path in [codex_file()?, claude_file()?] {
        let before = read_text(&path)?;
        let after = if adding {
            policy::upsert(&before)?
        } else {
            policy::remove(&before)?
        };
        if after != before {
            writes.push((path, (!after.is_empty()).then_some(after)));
        }
    }
    let skill = skill_file()?;
    let existing = read_text(&skill)?;
    let managed = existing.is_empty() || existing.contains("managed-by: autorouter");
    if adding && existing != SKILL {
        if !managed {
            return Err(format!("{} is not managed by AutoRouter", skill.display()).into());
        }
        writes.push((skill.clone(), Some(SKILL.into())));
    } else if !adding && !existing.is_empty() && managed {
        writes.push((skill.clone(), None));
    }
    if let Some(text) = hooked(&read_text(&settings)?, adding)? {
        writes.push((settings, Some(text)));
    }
    for (path, text) in &writes {
        replace(path, text.as_deref(), &backup)?;
    }
    if !adding && let Some(folder) = skill.parent() {
        let _ = fs::remove_dir(folder);
    }
    Ok(json!({
        "changed": writes.iter().map(|w| w.0.clone()).collect::<Vec<_>>(),
        "backup": backup.exists().then_some(backup),
    }))
}

fn describe(path: PathBuf) -> Value {
    let text = fs::read_to_string(&path).unwrap_or_default();
    let state = if policy::current(&text) {
        "current"
    } else if policy::present(&text) {
        "stale or damaged"
    } else {
        "not installed"
    };
    json!({"file": path, "policy": state, "file_bytes": text.len()})
}

fn status() -> Result<Value> {
    let start = Instant::now();
    let settings = read_text(&claude_home()?.join("settings.json"))?;
    let (codex, claude) = (describe(codex_file()?), describe(claude_file()?));
    Ok(json!({
        "enabled": enabled(),
        "version": VERSION,
        "policy_bytes": POLICY.len(),
        "section_bytes": policy::section().len(),
        "codex": codex,
        "claude_code": claude,
        "skill": read_text(&skill_file()?)? == SKILL,
        "compaction_hook": settings.contains(HOOK),
        "memory_hook": settings.contains(PROMPT_HOOK),
        "additional_inference_calls": 0,
        "prepare_ms": (start.elapsed().as_secs_f64() * 1_000_000.0).round() / 1000.0,
    }))
}

/// The vault the operator granted to this repository, if any.
fn granted_vault(root: &Path) -> Option<PathBuf> {
    let profile = crate::fusion::profile(root)?;
    let vault = PathBuf::from(profile["vault"].as_str()?);
    (profile["root"].as_str() == root.to_str() && vault.is_dir()).then_some(vault)
}

/// Notes the checkout has left behind: records whose dependencies changed, and older notes
/// written on a commit that is not in HEAD.
fn stale_notes(root: &Path, vault: &Path) -> Vec<(String, String)> {
    let mut checker = validity::Checker::new(root);
    let mut stale: Vec<(String, String)> = fs::read_dir(vault)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("Fusion-"))
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let text = fs::read_to_string(e.path()).unwrap_or_default();
            let record = validity::parse(text.split("---\n").nth(1).unwrap_or(""));
            if record.typed {
                let (state, reason) = checker.assess(&record)?;
                return (state == validity::State::Revalidation).then_some((name, reason));
            }
            let revision = record.revision?;
            std::process::Command::new("git")
                .arg("-C")
                .arg(root)
                .args(["merge-base", "--is-ancestor", &revision, "HEAD"])
                .output()
                // Status 1 is "not an ancestor"; an unknown object belongs to another repository.
                .is_ok_and(|o| o.status.code() == Some(1))
                .then(|| (name, "recorded on a revision that is not in HEAD".into()))
        })
        .collect();
    stale.sort();
    stale
}

fn audit() -> Result<Value> {
    let mut findings = Vec::new();
    let status = status()?;
    for host in ["codex", "claude_code"] {
        if enabled() && status[host]["policy"] != "current" {
            findings.push(json!({"file": status[host]["file"], "issue": status[host]["policy"]}));
        }
    }
    let root = crate::fusion::repository().ok();
    let mut files = vec![codex_file()?, claude_file()?];
    if let Some(root) = &root {
        files.extend([root.join("AGENTS.md"), root.join("CLAUDE.md")]);
    }
    let first = POLICY.lines().next().unwrap_or_default();
    let mut seen = [0, 0];
    for (index, path) in files.iter().enumerate() {
        let text = read_text(path)?;
        if crate::fusion::protocol::secret(&text) {
            findings.push(json!({"file": path, "issue": "credential-like text"}));
        }
        // Each host reads its own global file and the project file of the same name.
        seen[index % 2] += text.matches(first).count();
    }
    for (count, host) in seen.iter().zip(["codex", "claude_code"]) {
        if *count > 1 {
            findings.push(json!({"host": host, "issue": "the policy is loaded more than once"}));
        }
    }
    if let Some(root) = &root
        && let Some(vault) = granted_vault(root)
    {
        for (note, issue) in stale_notes(root, &vault) {
            findings.push(json!({"note": note, "issue": issue}));
        }
    }
    Ok(json!({"ok": findings.is_empty(), "findings": findings}))
}

/// Brings stale installed copies up to date and reindexes the granted vault.
fn refresh() -> Result<Value> {
    let installed = [codex_file()?, claude_file()?]
        .iter()
        .any(|p| fs::read_to_string(p).is_ok_and(|t| policy::present(&t)));
    let mut report = Map::new();
    if installed {
        report.insert("instructions".into(), install(true)?);
    }
    if let Some(root) = crate::fusion::repository().ok()
        && let Some(vault) = granted_vault(&root)
    {
        let database = state_root()?.join("memory.sqlite");
        let mut memory = autorouter_core::memory::Memory::open(&vault, &database)?;
        let (notes, updated) = memory.reindex()?;
        report.insert("memory".into(), json!({"notes": notes, "updated": updated}));
    }
    Ok(report.into())
}

fn inspect(task: Option<&str>) -> Result<Value> {
    let Some(task) = task else {
        return Ok(
            json!({"version": VERSION, "policy": POLICY, "compaction": COMPACTION,
            "depths": ["quick", "standard", "deep"]}),
        );
    };
    crate::fusion::context_receipt(&crate::fusion::repository()?, task)
}

/// The JSON a host passes to a hook. Nothing is read from a terminal.
fn hook_input() -> Value {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return Value::Null;
    }
    let mut text = String::new();
    let _ = stdin.lock().take(4_000_000).read_to_string(&mut text);
    serde_json::from_str(&text).unwrap_or_default()
}

/// Where the notes one Claude Code session already has are remembered.
fn carried_file(session: &str) -> Result<PathBuf> {
    let name = autorouter_core::validity::digest(session.as_bytes());
    Ok(state_root()?.join("recall").join(format!("{name}.json")))
}

/// Prints the project notes for a Claude Code prompt, only when they differ from what the
/// session was last given.
fn prompt_hook(input: &Value) -> Result<()> {
    let field = |key: &str| input[key].as_str().ok_or("The hook input is incomplete");
    let file = carried_file(field("session_id")?)?;
    let saved: Value = fs::read(&file)
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default();
    let mut notes = saved["notes"].as_array().cloned().unwrap_or_default();
    let cwd = Path::new(field("cwd")?);
    let Some(text) = crate::recall::turn(cwd, "anthropic", field("prompt")?, &mut notes) else {
        return Ok(());
    };
    let digest = autorouter_core::validity::digest(text.as_bytes());
    if saved["digest"] == digest.as_str() {
        return Ok(());
    }
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(
        &file,
        serde_json::to_vec(&json!({"notes": notes, "digest": digest}))?,
    )?;
    println!(
        "{}",
        json!({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit",
                                       "additionalContext": text}})
    );
    Ok(())
}

/// `autorouter context status|inspect [TASK]|refresh|audit|install|uninstall|on|off`.
/// Returns nothing when it has written its own text.
pub fn command(args: &[String]) -> Result<Option<Value>> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    Ok(Some(match args.as_slice() {
        [] | ["status"] => status()?,
        ["inspect"] => inspect(None)?,
        ["inspect", task] => inspect(Some(task))?,
        ["refresh"] => refresh()?,
        ["audit"] => audit()?,
        ["install"] => install(true)?,
        ["uninstall"] => install(false)?,
        [switch @ ("on" | "off")] => {
            let root = state_root()?;
            fs::create_dir_all(&root)?;
            let value = json!({"enabled": *switch == "on"}).to_string();
            replace(
                &root.join("context.json"),
                Some(&value),
                &root.join("context-backups"),
            )?;
            json!({"enabled": enabled(),
                "note": "Installed instruction files still load; `context uninstall` removes them."})
        }
        ["hook", "user-prompt"] => {
            // A prompt is never held up or failed for the sake of a note.
            let _ = prompt_hook(&hook_input());
            return Ok(None);
        }
        ["hook", "pre-compact"] => {
            // Compaction may summarise the notes away, so the next prompt is given them again.
            if let Some(file) = hook_input()["session_id"].as_str().map(carried_file) {
                let _ = fs::remove_file(file?);
            }
            if enabled() {
                println!("{COMPACTION}");
            }
            return Ok(None);
        }
        _ => {
            return Err(
                "Usage: autorouter context status|inspect [TASK]|refresh|audit|install|uninstall|on|off"
                    .into(),
            );
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depth_follows_the_demand() {
        assert_eq!(depth("Rename that file"), "quick");
        assert_eq!(depth("Diagnose the deadlock in the scheduler"), "deep");
        assert_eq!(depth("Add a retry to the upload handler"), "standard");
    }
}
