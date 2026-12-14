//! Operator administration that needs no task: provider diagnostics, notes, toolchains, host
//! registration, the local model and Claude Code setup. Ported from the Python commands, which
//! still serve any form `command` returns `None` for.

use super::{Fail, admit, atomic, git, local, protocol, record, toolchain, workspace_dir};
use autorouter_core::{graph, memory::Memory, task::Store};
use autorouter_providers::{Anthropic, Provider};
use serde_json::{Map, Value, json};
use std::{
    env, fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Output},
};

type Outcome = Result<Option<Value>, Fail>;

fn invalid(message: impl Into<String>) -> Fail {
    Fail::Invalid(message.into())
}
fn runtime(error: impl std::fmt::Display) -> Fail {
    Fail::Runtime(error.to_string())
}

fn home() -> Result<PathBuf, Fail> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| runtime("HOME is not set"))
}

fn set(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn state_home() -> Result<PathBuf, Fail> {
    Ok(match set("AUTOROUTER_HOME") {
        Some(path) => path,
        None => home()?.join(".local/state/autorouter"),
    })
}

fn codex_home() -> Result<PathBuf, Fail> {
    Ok(match set("CODEX_HOME") {
        Some(path) => path,
        None => home()?.join(".codex"),
    })
}

/// Packaged text assets ship with the release sources.
fn assets() -> Result<PathBuf, Fail> {
    Ok(set("AUTOROUTER_RELEASE")
        .ok_or_else(|| runtime("This command requires an installed AutoRouter release"))?
        .join("src/autorouter/assets"))
}

fn read_json(path: &Path) -> Result<Option<Value>, Fail> {
    match fs::read(path) {
        Ok(raw) => serde_json::from_slice(&raw)
            .map(Some)
            .map_err(|e| invalid(format!("{}: {e}", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(runtime(e)),
    }
}

fn make_private(directory: &Path) -> Result<(), Fail> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .map_err(runtime)
}

fn on_path(name: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?)
        .map(|d| d.join(name))
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

fn run_output(program: &Path, args: &[&str]) -> Result<Output, Fail> {
    // `timeout` bounds a host client that hangs on the terminal or the network.
    Command::new("timeout")
        .arg("60")
        .arg(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(runtime)
}

const PROVIDER_NAMES: [&str; 4] = ["openai", "anthropic", "local", "mock"];

fn providers(doctor: bool, codex: &Option<String>) -> Value {
    let items: Map<String, Value> = PROVIDER_NAMES
        .iter()
        .map(|name| ((*name).to_owned(), admit::probe(name, codex.clone())))
        .collect();
    if !doctor {
        return items.into();
    }
    let python = Command::new("python3")
        .args(["-c", "import platform; print(platform.python_version())"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
    let isolated = tempfile::Builder::new()
        .prefix("autorouter-doctor-")
        .tempdir()
        .ok()
        .and_then(|directory| {
            let argv = git::verification_argv(
                &["true".into()],
                directory.path(),
                4.0,
                &git::Sandbox::default(),
            )
            .ok()?;
            Command::new("timeout")
                .arg("4")
                .args(&argv)
                .output()
                .ok()
                .filter(|o| o.status.success())
        })
        .is_some();
    json!({"providers": items, "checks": {
        "git": on_path("git").is_some(),
        "python": python,
        "native_claude": super::claude_installed(),
        "verification": if isolated { "isolated" } else { "unavailable" },
    }})
}

/// `json.dumps(ensure_ascii=True)`: non-ASCII only ever occurs inside strings.
fn ascii(value: &Value) -> Result<String, Fail> {
    let text = serde_json::to_string_pretty(value).map_err(runtime)?;
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    Ok(out)
}

/// Publishes an operator-requested, content-addressed task receipt into the project vault.
fn remember(root: &Path, task: &str) -> Result<Value, Fail> {
    let directory = workspace_dir(root)
        .map_err(runtime)?
        .join("fusion")
        .join(task);
    // Reject an unknown identifier before creating anything for it.
    Store::open(
        &workspace_dir(root)
            .map_err(runtime)?
            .join("fusion/tasks.sqlite"),
    )
    .map_err(runtime)?
    .get(task)
    .map_err(|e| invalid(e.to_string()))?;
    let _lock = admit::task_lock(&directory)?;
    save_note(root, task)
}

/// Writes the note. The caller holds the task's lock.
pub(super) fn save_note(root: &Path, task: &str) -> Result<Value, Fail> {
    let workspace = workspace_dir(root).map_err(runtime)?;
    let mut store = Store::open(&workspace.join("fusion/tasks.sqlite")).map_err(runtime)?;
    store.get(task).map_err(|e| invalid(e.to_string()))?;
    let mut saved = store.get(task).map_err(runtime)?;
    let state = serde_json::to_value(&saved).map_err(runtime)?;
    let profile = read_json(&workspace.join("profile.json"))?.unwrap_or_default();
    let vault = profile["vault"]
        .as_str()
        .filter(|_| profile["root"].as_str() == root.to_str())
        .ok_or_else(|| invalid("Configure a project vault with autorouter workspace"))?;
    let vault = PathBuf::from(vault);
    if fs::canonicalize(&vault).map_err(runtime)? != vault || !vault.is_dir() {
        return Err(invalid("Vault identity changed"));
    }
    let revision = state["integration"]["commit"]
        .as_str()
        .or(state["base"].as_str())
        .ok_or_else(|| invalid("The task records no revision"))?;
    let list = |key: &str| state[key].as_array().cloned().unwrap_or_default();
    let nodes: Vec<&Value> = state["nodes"]
        .as_object()
        .into_iter()
        .flat_map(Map::values)
        .collect();
    let handed = |field: &str| -> Vec<Value> {
        nodes
            .iter()
            .flat_map(|n| n["handoff"][field].as_array().cloned().unwrap_or_default())
            .collect()
    };
    let record = json!({
        "task": state["id"], "objective": state["objective"], "status": state["status"],
        "baseline": state["base"], "git_revision": revision,
        "decisions": state["route"], "files": state["files"],
        "graph": nodes.iter().map(|n| json!({"id": n["id"], "objective": n["objective"],
            "depends_on": n["depends_on"], "status": n["status"]})).collect::<Vec<_>>(),
        "verified_commands": list("verification").iter()
            .filter(|r| r["revision"] == revision && r["passed"] == true)
            .map(|r| json!({"argv": r["argv"], "log_sha256": r["sha256"]})).collect::<Vec<_>>(),
        "unsuccessful_attempts": list("attempts").iter()
            .filter(|a| ["blocked", "failed", "lost"].iter().any(|s| a["status"] == *s))
            .map(|a| json!({"provider": a["provider"], "model": a["model"],
                "failure": a["failure"], "prompt_sha256": a["prompt_sha256"]})).collect::<Vec<_>>(),
        "unverified_findings": handed("findings"),
        "open_questions": handed("blockers"),
    });
    let id = saved.id.clone();
    if crate::context::enabled() {
        let note = record::compose(root, &vault, &state, revision, super::run::now() as u64);
        if note.text.len() > 64_000 || protocol::secret(&note.text) {
            return Err(invalid(
                "Task note exceeds limits or contains credential-like text",
            ));
        }
        let destination = vault.join(&note.name);
        let current = fs::read_to_string(&destination).ok();
        if current.as_deref() != Some(note.text.as_str()) {
            if note.existing.is_none() && current.is_some() {
                return Err(invalid("Task note collision or user edit"));
            }
            atomic(&destination, note.text.as_bytes()).map_err(runtime)?;
        }
        let receipt = json!({"path": note.name, "sha256": record::digest(&note.text),
            "revision": revision, "duplicate": note.existing.is_some()});
        saved.rest.insert("memory_receipt".into(), receipt.clone());
        store
            .save(&saved, "note-published", &receipt)
            .map_err(runtime)?;
        return Ok(receipt);
    }
    let text = format!(
        "---\nkind: fusion-task\ngit_revision: {revision}\n---\n# Fusion task {id}\n\n```json\n{}\n```\n",
        ascii(&record)?
    );
    if text.len() > 64_000 || protocol::secret(&text) {
        return Err(invalid(
            "Task note exceeds limits or contains credential-like text",
        ));
    }
    let digest = super::sha256(text.as_bytes());
    let relative = format!("Fusion-{id}-{}.md", &digest[..16]);
    let destination = vault.join(&relative);
    let mut pending = tempfile::Builder::new()
        .prefix(".fusion-")
        .tempfile_in(&vault)
        .map_err(runtime)?;
    pending.write_all(text.as_bytes()).map_err(runtime)?;
    pending.as_file().sync_all().map_err(runtime)?;
    if let Err(error) = fs::hard_link(pending.path(), &destination) {
        if error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(runtime(error));
        }
        let same = fs::symlink_metadata(&destination).is_ok_and(|m| m.is_file())
            && fs::read(&destination).is_ok_and(|raw| raw == text.as_bytes());
        if !same {
            return Err(invalid("Task note collision or user edit"));
        }
    }
    let receipt = json!({"path": relative, "sha256": digest, "revision": revision});
    saved.rest.insert("memory_receipt".into(), receipt.clone());
    store
        .save(&saved, "note-published", &receipt)
        .map_err(runtime)?;
    Ok(receipt)
}

fn toolchains(words: &[&str]) -> Outcome {
    let [operation, items @ ..] = words else {
        return Ok(None);
    };
    let state = state_home()?;
    let owned: Vec<String> = items.iter().map(|s| (*s).to_owned()).collect();
    Ok(Some(match (*operation, items) {
        ("list", _) => toolchain::profile(None, &[], &state)?,
        ("suggest", _) => {
            let root = items
                .first()
                .map_or_else(env::current_dir, |p| Ok(PathBuf::from(p)))
                .map_err(runtime)?;
            json!({"suggested": toolchain::discover(&root)})
        }
        ("check" | "save" | "remove", []) => {
            return Err(invalid("Give a profile name or specification"));
        }
        ("check", _) => {
            let found = toolchain::resolve(&owned, &state)?;
            json!({"toolchains": found.labels,
                "read_only_mounts": found.mounts.iter().map(|(host, _)| host).collect::<Vec<_>>(),
                "editable_sources": found.sources})
        }
        ("save", [_]) => return Err(invalid("Use save NAME SPEC...")),
        ("save", [name, ..]) => toolchain::profile(Some(name), &owned[1..], &state)?,
        ("remove", [name, ..]) => toolchain::profile(Some(name), &[], &state)?,
        _ => return Ok(None),
    }))
}

/// The official client with only what it needs to reach its own credential store.
fn official(codex: &str, args: &[&str]) -> Command {
    let mut command = Command::new(codex);
    command.args(args).env_clear();
    for name in [
        "PATH",
        "LANG",
        "LC_ALL",
        "TERM",
        "HOME",
        "USER",
        "LOGNAME",
        "CODEX_HOME",
        "XDG_DATA_HOME",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
    ] {
        if let Some(value) = env::var_os(name) {
            command.env(name, value);
        }
    }
    command
}

/// Sign-in and sign-out go through the official client; nothing here reads a credential.
fn connect(action: &str, words: &[&str], codex: &Option<String>) -> Outcome {
    let done = |name: &str, state: &str| Ok(Some(json!({"provider": name, "state": state})));
    match (action, words) {
        ("connect", ["openai"]) => {
            let codex = codex
                .as_deref()
                .ok_or_else(|| invalid("Install the official Codex CLI"))?;
            let probe = official(codex, &["login", "status"])
                .output()
                .map_err(runtime)?;
            let text = [probe.stdout, probe.stderr].concat();
            if !probe.status.success() || !String::from_utf8_lossy(&text).contains("ChatGPT") {
                let status = official(codex, &["login"]).status().map_err(runtime)?;
                if !status.success() {
                    return Err(runtime("Sign-in did not complete"));
                }
            }
            admit::enable("openai")?;
            done("openai", "configured")
        }
        ("connect", ["anthropic"]) => {
            println!("Use the official Claude Code client and follow its native sign-in flow.");
            println!("Prepare a manual transfer with autorouter handoff anthropic TASK.");
            admit::connection("anthropic", false, None).map(Some)
        }
        ("connect", ["anthropic", a, b])
            if [*a, *b].contains(&"--api") && [*a, *b].contains(&"--allow-paid") =>
        {
            // A key status read is free; inference still needs a per-task opt-in.
            Anthropic::from_env()
                .status(true, &mut admit::Discovery)
                .map_err(|e| Fail::Provider(e.message))?;
            admit::enable_anthropic_api()?;
            done("anthropic", "configured")
        }
        ("disconnect", ["openai", "--logout"] | ["--logout"] | ["--logout", "openai"]) => {
            let codex = codex
                .as_deref()
                .ok_or_else(|| invalid("Use the official provider client to sign out"))?;
            let status = official(codex, &["logout"]).status().map_err(runtime)?;
            if !status.success() {
                return Err(runtime("Sign-out did not complete"));
            }
            admit::connection("openai", true, None).map(Some)
        }
        _ => Ok(None),
    }
}

const SKILLS: [&str; 4] = [
    "fusion-task",
    "fusion-review",
    "fusion-status",
    "fusion-submit",
];
const SERVER: &str = "fusion";

fn claude(words: &[&str]) -> Outcome {
    let force = words.contains(&"--force");
    let skills = home()?.join(".claude/skills");
    let binary = on_path("claude");
    match words.first().copied() {
        Some("install") => {
            let binary = binary.ok_or_else(|| {
                invalid("Claude Code is not installed (code.claude.com); nothing changed.")
            })?;
            let mut done = Vec::new();
            for name in SKILLS {
                let source = assets()?.join("claude-skills").join(name).join("SKILL.md");
                let destination = skills.join(name).join("SKILL.md");
                let content = fs::read(&source).map_err(runtime)?;
                if !force && fs::read(&destination).is_ok_and(|old| old != content) {
                    done.push(format!(
                        "{name}: differs from the installed copy, left alone (use --force)"
                    ));
                    continue;
                }
                fs::create_dir_all(skills.join(name)).map_err(runtime)?;
                fs::write(&destination, content).map_err(runtime)?;
                done.push(format!("{name}: installed"));
            }
            let have = run_output(&binary, &["mcp", "get", SERVER])?
                .status
                .success();
            if have && !force {
                done.push("mcp server: already registered".into());
            } else {
                if have {
                    run_output(&binary, &["mcp", "remove", "--scope", "user", SERVER])?;
                }
                let launcher = home()?.join(".local/bin/autorouter").display().to_string();
                let add = run_output(
                    &binary,
                    &[
                        "mcp",
                        "add",
                        "--scope",
                        "user",
                        SERVER,
                        "--",
                        &launcher,
                        "fusion-mcp",
                    ],
                )?;
                done.push(if add.status.success() {
                    "mcp server: registered (user scope, stdio, no network)".into()
                } else {
                    let text = if add.stderr.is_empty() {
                        add.stdout
                    } else {
                        add.stderr
                    };
                    let text: String = String::from_utf8_lossy(&text)
                        .trim()
                        .chars()
                        .take(200)
                        .collect();
                    format!("mcp server: FAILED {text}")
                });
            }
            println!("{}", done.join("\n"));
            println!(
                "\nIn your own Claude Code session use /fusion-task, /fusion-review, /fusion-status, /fusion-submit."
            );
            println!(
                "Fusion never uses your Claude subscription credentials; nothing runs until you invoke a skill."
            );
            Ok(Some(Value::Null))
        }
        Some("status") => {
            let installed: Map<String, Value> = SKILLS
                .iter()
                .map(|n| {
                    (
                        (*n).to_owned(),
                        skills.join(n).join("SKILL.md").is_file().into(),
                    )
                })
                .collect();
            let mut out = json!({"claude_installed": binary.is_some(), "skills": installed});
            if let Some(binary) = binary {
                let got = run_output(&binary, &["mcp", "get", SERVER])?;
                let text = if got.stdout.is_empty() {
                    got.stderr
                } else {
                    got.stdout
                };
                out["mcp"] = String::from_utf8_lossy(&text)
                    .trim()
                    .chars()
                    .take(400)
                    .collect::<String>()
                    .into();
            }
            Ok(Some(out))
        }
        Some("uninstall") => {
            for name in SKILLS {
                let _ = fs::remove_dir_all(skills.join(name));
            }
            if let Some(binary) = binary {
                run_output(&binary, &["mcp", "remove", "--scope", "user", SERVER])?;
            }
            println!("removed fusion skills and MCP registration");
            Ok(Some(Value::Null))
        }
        _ => Err(invalid(
            "usage: autorouter claude install|status|uninstall [--force]",
        )),
    }
}

/// A short CPU sweep with llama-bench.
fn bench() -> Result<Value, Fail> {
    let capabilities = local::capabilities()?;
    let (Some(server), Some(model)) = (
        capabilities["server"].as_str(),
        capabilities["model"].as_str(),
    ) else {
        return Err(invalid("llama-server or model missing"));
    };
    let directory = Path::new(server).parent().unwrap_or(Path::new("/"));
    let program = directory.join("llama-bench");
    if !program.exists() {
        return Err(invalid("llama-bench not found"));
    }
    let mut rows = Vec::new();
    for threads in [2, 4, 6, 12] {
        let out = Command::new("timeout")
            .arg("300")
            .arg(&program)
            .args([
                "-m",
                model,
                "-t",
                &threads.to_string(),
                "-p",
                "128",
                "-n",
                "64",
            ])
            .args(["-r", "1", "-o", "json", "-ngl", "0"])
            .env("LD_LIBRARY_PATH", directory)
            .output()
            .map_err(runtime)?;
        match serde_json::from_slice::<Vec<Value>>(&out.stdout) {
            Ok(items) => rows.extend(items.iter().map(|item| {
                json!({"threads": threads,
                    "test": if item["n_prompt"].as_u64().is_some_and(|n| n > 0) { "pp128" } else { "tg64" },
                    "tokens_per_second": (item["avg_ts"].as_f64().unwrap_or(0.0) * 100.0).round() / 100.0})
            })),
            Err(_) => {
                let text = if out.stderr.is_empty() { out.stdout } else { out.stderr };
                let text = String::from_utf8_lossy(&text).trim().to_owned();
                let tail: String = text.chars().skip(text.chars().count().saturating_sub(200)).collect();
                rows.push(json!({"threads": threads, "error": tail}));
            }
        }
    }
    let gpu = if capabilities["gpu_usable"] == true {
        "see gpu_backends"
    } else {
        "not measurable: this llama.cpp build has no GPU backend"
    };
    Ok(json!({"capabilities": capabilities, "cpu": rows, "gpu": gpu}))
}

fn local_model(words: &[&str]) -> Outcome {
    Ok(Some(match words {
        [] | ["status", ..] => local::status()?,
        ["start", ..] => local::start(false)?,
        ["stop", ..] => local::stop()?,
        ["capabilities", ..] => local::capabilities()?,
        ["bench", ..] => bench()?,
        ["configure", pairs @ ..] => {
            let mut request = Map::new();
            for (key, value) in pairs.iter().filter_map(|p| p.split_once('=')) {
                let number: i64 = value
                    .parse()
                    .map_err(|_| invalid(format!("{key} must be a number")))?;
                request.insert(key.to_owned(), number.into());
            }
            local::configure(&request.into())?
        }
        _ => {
            return Err(invalid(
                "usage: autorouter local status|start|stop|capabilities|bench|configure threads=N context=N idle_seconds=N gpu_layers=N",
            ));
        }
    }))
}

/// Recommends a speed tier from a forecast the host supplies. It never changes billing.
pub fn recommend_speed(forecast: &Value) -> Result<Value, Fail> {
    if !forecast.is_object() {
        return Err(invalid("The forecast must be an object"));
    }
    let tiers = ["standard", "fast", "ultrafast"];
    if let Some(manual) = forecast["manual"].as_str().filter(|m| tiers.contains(m)) {
        return Ok(json!({"tier": manual, "reason": "manual"}));
    }
    let preference = forecast
        .get("preference")
        .map_or(Some("balanced"), Value::as_str)
        .filter(|p| ["economy", "balanced", "speed-first"].contains(p))
        .ok_or_else(|| invalid("Unknown performance preference"))?;
    let standard = |reason: &str| Ok(json!({"tier": "standard", "reason": reason}));
    let truthy = |v: &Value| !matches!(v, Value::Null | Value::Bool(false));
    if preference == "economy" || forecast["interactive"] != true {
        return standard("economy or background");
    }
    if forecast["residency_allowed"] != true {
        return standard("residency approval missing");
    }
    if truthy(&forecast["rate_limited"]) || truthy(&forecast["provider_degraded"]) {
        return standard("provider cooldown");
    }
    let number = |v: &Value| v.as_f64().filter(|n| n.is_finite() && *n >= 0.0);
    let budget = number(&forecast["remaining_budget"]);
    let baseline = number(&forecast["model_seconds"]["standard"]).filter(|b| *b != 0.0);
    let tools = number(&forecast["tool_seconds"]);
    let (Some(budget), Some(baseline), Some(tools)) = (budget, baseline, tools) else {
        return standard("insufficient telemetry or short task");
    };
    if baseline + tools < 3.0 {
        return standard("insufficient telemetry or short task");
    }
    let default = if preference == "speed-first" {
        0.15
    } else {
        0.25
    };
    let threshold = forecast
        .get("minimum_gain")
        .map_or(Some(default), number)
        .filter(|t| *t > 0.0 && *t <= 1.0)
        .ok_or_else(|| invalid("minimum_gain must be greater than zero and at most one"))?;
    let supported = protocol::text_list(&forecast["supported"]);
    let mut choices: Vec<(f64, f64, &str)> = Vec::new();
    for tier in &tiers[1..] {
        if *tier == "ultrafast" && forecast["allow_ultrafast"] != true {
            continue;
        }
        let cost = number(&forecast["premium_upper_bound"][*tier]);
        let expected = number(&forecast["model_seconds"][*tier]);
        let miss = forecast["cache_loss_seconds"]
            .get(*tier)
            .map_or(Some(0.0), number);
        let (Some(cost), Some(expected), Some(miss)) = (cost, expected, miss) else {
            continue;
        };
        if !supported.iter().any(|s| s == tier) || cost > budget {
            continue;
        }
        let saved = baseline - expected - miss;
        let needed = if forecast["previous"] == *tier {
            threshold * 0.65
        } else {
            threshold
        };
        if saved / (baseline + tools) >= needed {
            choices.push((saved, -cost, tier));
        }
    }
    match choices
        .into_iter()
        .max_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
    {
        Some((saved, _, tier)) => Ok(
            json!({"tier": tier, "reason": "bounded critical-path saving",
            "estimated_saved_seconds": (saved * 10.0).round() / 10.0}),
        ),
        None => standard("premium or latency threshold"),
    }
}

fn preference(name: &str) -> Result<PathBuf, Fail> {
    let base = match set("XDG_CONFIG_HOME") {
        Some(path) => path,
        None => home()?.join(".config"),
    };
    Ok(base.join("autorouter").join(name))
}

fn mark(path: &Path, present: bool) -> Result<(), Fail> {
    if present {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(runtime)?;
        }
        fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)
            .map_err(runtime)?;
    } else if let Err(e) = fs::remove_file(path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(runtime(e));
    }
    Ok(())
}

/// Opt-in markers read by the launchers.
fn marker(words: &[&str]) -> Outcome {
    match words {
        [
            feature @ ("routing" | "code-mode"),
            action @ ("status" | "on" | "off"),
        ] => {
            let code = *feature == "code-mode";
            let path = preference(if code { "code-mode" } else { "routing-off" })?;
            if *action != "status" {
                mark(&path, (*action == "on") == code)?;
            }
            let status = if path.is_file() == code { "on" } else { "off" };
            if code {
                println!(
                    "AutoRouter Code Mode opt-in is {status}. Provider-defined tool modes still apply."
                );
            } else {
                println!("Automatic routing is {status} for new launches.");
            }
        }
        ["update", "auto-activate", action @ ("on" | "off")] => {
            mark(&preference("auto-activate")?, *action == "on")?;
            println!("Automatic activation {action}");
        }
        _ => return Ok(None),
    }
    Ok(Some(Value::Null))
}

fn directories(path: &Path) -> Vec<PathBuf> {
    fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect()
}

fn artifacts() -> Result<Value, Fail> {
    let root = codex_home()?.join("autorouter/tool-artifacts");
    let mut unresolved: Vec<String> = directories(&root)
        .iter()
        .flat_map(|d| directories(d))
        .filter(|d| d.join("started.json").exists() && !d.join("result.json").is_file())
        .map(|d| d.display().to_string())
        .collect();
    unresolved.sort();
    let tail = unresolved.len().saturating_sub(20);
    Ok(
        json!({"directory": root, "unresolvedCount": unresolved.len(),
        "unresolved": unresolved[tail..]}),
    )
}

fn lock_file() -> Result<Value, Fail> {
    read_json(&assets()?.join("integrations.lock.json"))?
        .ok_or_else(|| runtime("The reviewed integration lock is missing"))
}

fn plugin_root(lock: &Value, name: &str) -> Result<PathBuf, Fail> {
    let version = lock["autorouter_plugins"][name]["version"]
        .as_str()
        .unwrap_or("");
    Ok(codex_home()?
        .join("plugins/cache")
        .join(name)
        .join(name)
        .join(version))
}

fn manifests(cache: &Path, name: &str) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = directories(cache)
        .iter()
        .flat_map(|market| directories(&market.join(name)))
        .flat_map(|version| {
            [
                version.join(".codex-plugin/plugin.json"),
                version.join("plugin.json"),
            ]
        })
        .filter(|p| p.is_file())
        .collect();
    found.sort();
    found
}

fn plugin_enabled(lock: &Value, config: &str, name: &str) -> Result<bool, Fail> {
    if lock["autorouter_plugins"][name].is_object() {
        let root = plugin_root(lock, name)?;
        let parent = root.parent().unwrap_or(&root);
        let installed: Vec<PathBuf> = directories(parent)
            .into_iter()
            .filter(|v| v.join(".codex-plugin/plugin.json").is_file())
            .collect();
        return Ok(installed == [root]);
    }
    // Only the `enabled` key of one plugin table is needed from the engine configuration.
    let header = format!(
        "[plugins.\"{name}@{}\"]",
        match name {
            "obsidian" => "obsidian-skills",
            other => other,
        }
    );
    Ok(config
        .lines()
        .map(str::trim)
        .skip_while(|line| *line != header)
        .skip(1)
        .take_while(|line| !line.starts_with('['))
        .any(|line| line.replace(' ', "") == "enabled=true"))
}

fn plugins() -> Result<Value, Fail> {
    let cache = codex_home()?.join("plugins/cache");
    let config = fs::read_to_string(codex_home()?.join("config.toml")).unwrap_or_default();
    let lock = lock_file()?;
    let ecc = [
        "context-budget",
        "database-migrations",
        "iterative-retrieval",
        "postgres-patterns",
        "rust-patterns",
        "rust-testing",
    ];
    let mut rows = Vec::new();
    for (name, operations) in [
        (
            "obsidian",
            json!(["Markdown", "wikilinks", "canvas", "bases"]),
        ),
        (
            "ponytail",
            json!(["review", "audit", "engineering discipline"]),
        ),
        (
            "rea",
            json!(["authorized static analysis", "Electron", "ELF"]),
        ),
        (
            "agent-skills",
            json!(["specification", "development workflow", "verification"]),
        ),
        ("ecc", json!(ecc)),
    ] {
        let found = manifests(&cache, name);
        let dependencies = match name {
            "rea" => json!(["node >=24.22.1 <25", "procps"]),
            "ponytail" => json!(["node"]),
            _ => json!([]),
        };
        rows.push(json!({"plugin": name, "tool_type": "plugin",
            "enabled": plugin_enabled(&lock, &config, name)?, "installed": !found.is_empty(),
            "manifest": found.last(), "operations": operations,
            "health": "installed; runtime probe required",
            "permissions": "Codex approvals and sandbox",
            "supported_models": "Codex tool-capable models", "overhead_ms": null,
            "dependencies": dependencies}));
    }
    let hub = on_path("cli-hub");
    rows.push(json!({"skill": "cli-anything",
        "installed": home()?.join(".codex/skills/cli-anything/SKILL.md").exists(),
        "operations": ["CLI generation", "harness validation"], "hub": hub,
        "health": if hub.is_some() { "installed" } else { "unavailable" }}));
    Ok(rows.into())
}

fn configuration_file() -> Result<(PathBuf, Value), Fail> {
    let path = match set("AUTOROUTER_CONFIG") {
        Some(path) => path,
        None => home()?.join(".config/autorouter/config.json"),
    };
    let config = read_json(&path)?.unwrap_or_default();
    Ok((path, config))
}

fn vault() -> Result<PathBuf, Fail> {
    Ok(match configuration_file()?.1["vault"].as_str() {
        Some(path) => PathBuf::from(path),
        None => home()?.join("Documents/AutoRouter-Brain"),
    })
}

fn graphs() -> Result<Value, Fail> {
    let release = set("AUTOROUTER_RELEASE")
        .map_or_else(env::current_dir, Ok)
        .map_err(runtime)?;
    let projects = graph::projects(&state_home()?, &configuration_file()?.1, &release, &home()?);
    Ok(Value::Object(
        projects
            .into_iter()
            .map(|(name, root, directory)| (name.to_string(), graph::status(&root, &directory)))
            .collect(),
    ))
}

fn capabilities(version: &str) -> Result<Value, Fail> {
    Ok(
        json!({"release": version, "integrations": plugins()?, "graphify": graphs()?,
        "models": "autorouter models status", "routing": "autorouter routing decisions",
        "code_mode_opt_in": preference("code-mode")?.is_file(),
        "knowledge": "autorouter-memory/knowledge_search",
        "roles": ["autorouter_explorer", "autorouter_reviewer", "autorouter_test_investigator"]}),
    )
}

/// `autorouter-admin memory ...` on the operator's own vault.
fn notes(words: &[&str]) -> Outcome {
    let [operation, rest @ ..] = words else {
        return Ok(None);
    };
    if rest.len() > 1
        || !["status", "doctor", "search", "reindex", "inspect", "repair"].contains(operation)
        || configuration_file()?.1["embeddings"]["enabled"] == true
    {
        return Ok(None);
    }
    let query = rest.first().copied().unwrap_or("");
    let state = state_home()?;
    make_private(&state)?;
    let database = state.join("memory.sqlite");
    let service = |action: &str| {
        let _ = Command::new("systemctl")
            .args(["--user", action, "autorouter-memory.service"])
            .output();
    };
    if *operation == "repair" {
        // The index is rebuildable: keep the old one aside and never touch the vault.
        service("stop");
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(runtime)?
            .as_secs();
        for suffix in ["", "-wal", "-shm"] {
            let index = state.join(format!("memory.sqlite{suffix}"));
            if index.exists() {
                fs::rename(
                    &index,
                    state.join(format!("memory.sqlite.backup-{stamp}{suffix}")),
                )
                .map_err(runtime)?;
            }
        }
    }
    let vault = vault()?;
    let mut memory = Memory::open(&vault, &database).map_err(|e| {
        runtime(format!(
            "Memory index unavailable: {e}; run autorouter-admin memory repair (backs up index, preserves vault)"
        ))
    })?;
    Ok(Some(match *operation {
        "search" => {
            memory.ensure_current().map_err(runtime)?;
            memory.search(query, 6, "").map_err(runtime)?.into()
        }
        "status" | "doctor" => memory.status().map_err(runtime)?,
        "inspect" => {
            let path = fs::canonicalize(vault.join(query)).map_err(runtime)?;
            if !path.starts_with(fs::canonicalize(&vault).map_err(runtime)?) {
                return Err(invalid("Path outside vault"));
            }
            let body = fs::read_to_string(path).map_err(runtime)?;
            if protocol::secret(&body) {
                return Err(invalid("Credential-like content excluded"));
            }
            println!("{body}");
            Value::Null
        }
        _ => {
            let start = std::time::Instant::now();
            let (notes, updated) = memory.reindex().map_err(runtime)?;
            if *operation == "repair" {
                service("start");
            }
            json!({"notes": notes, "updated": updated,
                "elapsed_ms": (start.elapsed().as_secs_f64() * 1_000_000.0).round() / 1000.0})
        }
    }))
}

/// Runs the reviewed AgentShield scanner against an isolated snapshot of the engine configuration.
fn audit() -> Result<Value, Fail> {
    let runner = home()?.join(".local/lib/autorouter/agentshield");
    let lock = lock_file()?;
    let installed = read_json(&runner.join("package-lock.json"))?
        .ok_or_else(|| runtime("AgentShield is not installed"))?;
    let package = &installed["packages"]["node_modules/ecc-agentshield"];
    if ["version", "integrity"]
        .iter()
        .any(|key| package[*key].is_null() || package[*key] != lock["agentshield"][*key])
    {
        return Err(invalid(
            "Installed AgentShield package differs from the reviewed release",
        ));
    }
    let (Some(bubblewrap), Some(node)) = (on_path("bwrap"), on_path("node")) else {
        return Err(invalid("AgentShield needs bubblewrap and Node"));
    };
    let codex = codex_home()?;
    let release = set("AUTOROUTER_RELEASE")
        .map_or_else(env::current_dir, Ok)
        .map_err(runtime)?;
    let stage = tempfile::Builder::new()
        .prefix("autorouter-audit-")
        .tempdir()
        .map_err(runtime)?;
    let mut sources = vec![
        (codex.join("config.toml"), "config.toml".to_owned()),
        (codex.join("AGENTS.md"), ".codex/AGENTS.md".into()),
        (codex.join("hooks.json"), ".codex/hooks.json".into()),
        (release.join("AGENTS.md"), "AGENTS.md".into()),
    ];
    for agent in directories(&release.join("config/agents")) {
        if agent.extension().is_some_and(|e| e == "toml") {
            let name = agent
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            sources.push((agent.clone(), format!(".codex/agents/{name}")));
        }
    }
    for (name, version) in [
        ("ponytail", Some("5.3.3")),
        ("obsidian", Some("1.2.0")),
        ("rea", Some("6.9.0")),
        ("agent-skills", None),
        ("ecc", None),
    ] {
        let root = match version {
            None => Some(plugin_root(&lock, name)?),
            Some(version) => directories(&codex.join("plugins/cache"))
                .iter()
                .map(|market| market.join(name).join(version))
                .find(|p| p.exists()),
        };
        let Some(root) = root else { continue };
        let manifest_path = root.join(".codex-plugin/plugin.json");
        if !manifest_path.is_file() {
            continue;
        }
        let manifest = read_json(&manifest_path)?.unwrap_or_default();
        sources.push((
            manifest_path,
            format!("plugins/{name}/.codex-plugin/plugin.json"),
        ));
        for (key, destination) in [("hooks", ".codex/hooks.json"), ("mcpServers", ".mcp.json")] {
            if let Some(value) = manifest[key].as_str()
                && let Ok(source) = fs::canonicalize(root.join(value))
                && source.starts_with(fs::canonicalize(&root).map_err(runtime)?)
            {
                sources.push((source, format!("plugins/{name}/{destination}")));
            }
        }
    }
    let mut captured = Vec::new();
    for (source, relative) in sources {
        if fs::symlink_metadata(&source).is_ok_and(|m| m.is_file() && m.len() <= 2_000_000) {
            let target = stage.path().join(&relative);
            fs::create_dir_all(target.parent().unwrap_or(stage.path())).map_err(runtime)?;
            fs::copy(&source, &target).map_err(runtime)?;
            captured.push(relative);
        }
    }
    let node = fs::canonicalize(node).map_err(runtime)?;
    let run = Command::new("timeout")
        .arg("30")
        .arg(bubblewrap)
        .args(["--die-with-parent", "--unshare-all", "--clearenv"])
        .args([
            "--ro-bind",
            "/usr",
            "/usr",
            "--ro-bind",
            "/lib",
            "/lib",
            "--ro-bind",
            "/lib64",
            "/lib64",
        ])
        .arg("--ro-bind")
        .arg(node)
        .arg("/node")
        .arg("--ro-bind")
        .arg(&runner)
        .arg("/scanner")
        .arg("--ro-bind")
        .arg(stage.path())
        .arg("/audit")
        .args([
            "--tmpfs", "/tmp", "--setenv", "HOME", "/tmp", "--dev", "/dev", "--proc", "/proc",
        ])
        .args([
            "--chdir",
            "/audit",
            "/node",
            "/scanner/node_modules/ecc-agentshield/dist/index.js",
        ])
        .args(["scan", "--path", "/audit", "--format", "json"])
        .output()
        .map_err(runtime)?;
    let code = run.status.code().unwrap_or(-1);
    let data: Value = serde_json::from_slice(&run.stdout).map_err(|_| {
        runtime(format!(
            "AgentShield failed inside bubblewrap (exit {code})"
        ))
    })?;
    // Keep detection and locations while withholding snippets that may contain credentials.
    let findings: Vec<Value> = data["findings"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| {
            Value::Object(
                ["id", "severity", "file", "line", "runtimeConfidence"]
                    .iter()
                    .filter_map(|k| item.get(k).map(|v| ((*k).to_owned(), v.clone())))
                    .collect(),
            )
        })
        .collect();
    let markers: Vec<&String> = captured
        .iter()
        .filter(|name| {
            protocol::secret(&String::from_utf8_lossy(
                &fs::read(stage.path().join(name)).unwrap_or_default(),
            ))
        })
        .collect();
    Ok(
        json!({"engine": "AgentShield 1.6.0", "scanner_exit": code, "scanned_files": captured,
        "findings": findings,
        "duplicate_configured_mcp": duplicate_servers(
            &fs::read_to_string(stage.path().join("config.toml")).unwrap_or_default()),
        "credential_markers": markers}),
    )
}

/// Names of enabled MCP servers that start the same command: a plain read of `[mcp_servers.*]`.
fn duplicate_servers(config: &str) -> Vec<Vec<String>> {
    let mut servers: Vec<(String, Vec<String>, bool)> = Vec::new();
    let mut current = false;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            let name = line
                .strip_prefix("[mcp_servers.")
                .and_then(|rest| rest.strip_suffix(']'))
                .filter(|rest| !rest.contains('.'));
            current = name.is_some();
            if let Some(name) = name {
                servers.push((name.trim_matches('"').to_owned(), Vec::new(), true));
            }
        } else if current && let Some((key, value)) = line.split_once('=') {
            let Some(server) = servers.last_mut() else {
                continue;
            };
            match key.trim() {
                "enabled" => server.2 = value.trim() != "false",
                "command" | "args" | "url" => {
                    server.1.push(format!("{}={}", key.trim(), value.trim()))
                }
                _ => {}
            }
        }
    }
    let mut groups: Vec<(Vec<String>, Vec<String>)> = Vec::new();
    for (name, mut identity, enabled) in servers {
        if !enabled {
            continue;
        }
        identity.sort();
        match groups.iter_mut().find(|(i, _)| *i == identity) {
            Some(group) => group.1.push(name),
            None => groups.push((identity, vec![name])),
        }
    }
    groups
        .into_iter()
        .filter(|(_, names)| names.len() > 1)
        .map(|(_, names)| names)
        .collect()
}

/// Commands this module serves. `None` leaves the form to the compatibility implementation.
pub fn command(
    action: &str,
    args: &[String],
    codex: Option<String>,
    version: &str,
) -> Option<Result<Value, Fail>> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let outcome: Outcome = match (action, words.as_slice()) {
        ("providers", []) | ("status", []) => Ok(Some(providers(false, &codex))),
        ("doctor", []) => Ok(Some(providers(true, &codex))),
        ("remember", [task]) if !task.starts_with('-') => super::repository()
            .map_err(runtime)
            .and_then(|root| remember(&root, task))
            .map(Some),
        ("toolchain", _) if !words.iter().any(|w| w.starts_with('-')) => toolchains(&words),
        ("connect" | "disconnect", _) => connect(action, &words, &codex),
        ("claude", _) => claude(&words),
        ("local", _) => local_model(&words),
        ("speed", ["--forecast", path]) => fs::read(path)
            .map_err(|e| invalid(format!("Invalid speed forecast: {e}")))
            .and_then(|raw| {
                serde_json::from_slice(&raw)
                    .map_err(|e| invalid(format!("Invalid speed forecast: {e}")))
            })
            .and_then(|forecast| recommend_speed(&forecast))
            .map(Some),
        ("routing" | "code-mode", [_]) | ("update", ["auto-activate", _]) => {
            marker(&[&[action], words.as_slice()].concat())
        }
        ("artifacts", ["status"]) => artifacts().map(Some),
        ("capabilities", []) => capabilities(version).map(Some),
        ("security", ["audit"]) => audit().map(Some),
        ("memory", _) => notes(&words),
        _ => Ok(None),
    };
    outcome.transpose()
}
