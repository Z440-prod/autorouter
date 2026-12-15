//! Native admission: everything `autorouter run` does before orchestration starts. The command
//! line, the intent gate, provider discovery, the task record and its knowledge. Ported from
//! `fusion_cli.py`; the task then runs in this process.

mod args;
mod index;
mod intent;
mod policy;
mod repos;
mod state;

pub(super) use policy::asks_for_claude;

pub(super) use repos::{specs as repo_specs, uncommitted};

use super::{Fail, protocol, run::now, task_id, workspace_dir};
use args::Options;
use autorouter_core::task::{Task, TaskStatus, totals};
use autorouter_providers::{Anthropic, Cancelled, Host, Local, OpenAi, Provider, loopback_url};
use serde_json::{Map, Value, json};
use std::{
    fs,
    io::{IsTerminal, Write},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    time::Duration,
};

/// How a `run` command ended, or why this binary leaves it to the compatibility backend.
pub enum Outcome {
    /// Printed; the process exits with this status.
    Done(i32),
    /// Nothing was written: the Python backend handles the whole command.
    Fallback(&'static str),
}

/// Where and how the official client is run.
pub struct Environment {
    pub codex: Option<String>,
}

enum Stop {
    Failed(Fail),
    Fallback(&'static str),
}

impl From<Fail> for Stop {
    fn from(fail: Fail) -> Self {
        Self::Failed(fail)
    }
}

fn runtime(error: impl std::fmt::Display) -> Fail {
    Fail::Runtime(error.to_string())
}

fn invalid(message: impl Into<String>) -> Fail {
    Fail::Invalid(message.into())
}

/// A short question to the local model the operator already runs, if any.
pub(super) fn local_ask(
    schema: &Value,
    system: &str,
    user: &str,
    max_tokens: u64,
) -> Option<Value> {
    let settings = state_home().ok()?.join("local-service/settings.json");
    let port = fs::read(settings)
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .and_then(|data| data["port"].as_u64())
        .unwrap_or(8765);
    autorouter_providers::ask(port, schema, system, user, max_tokens)
}

fn state_home() -> Result<PathBuf, Fail> {
    workspace_dir(Path::new("/"))
        .map_err(runtime)?
        .ancestors()
        .nth(2)
        .map(Path::to_path_buf)
        .ok_or_else(|| runtime("Invalid state directory"))
}

/// The operator's provider configuration.
pub(super) fn configuration() -> Result<Value, Fail> {
    match fs::read(state_home()?.join("fusion-providers.json")) {
        Ok(raw) => serde_json::from_slice(&raw).map_err(|e| invalid(e.to_string())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(error) => Err(runtime(error)),
    }
}

struct Adapter {
    name: String,
    status: Value,
    /// What the provider thread needs to build its own adapter.
    spec: Value,
}

pub(super) struct Discovery;

impl Host for Discovery {
    fn event(&mut self, _: Value) {}
    fn usage(&mut self, _: &Map<String, Value>) {}
    fn tool(&mut self, _: &Value) -> (bool, String) {
        (false, "No tools are offered during discovery".to_owned())
    }
    fn poll(&mut self) -> Result<Option<String>, Cancelled> {
        if super::interrupted() {
            return Err(Cancelled);
        }
        Ok(None)
    }
}

/// The offline fixture used by tests and demonstrations.
fn mock(fixture: &str) -> Result<(Value, Value), Fail> {
    let path = Path::new(fixture)
        .canonicalize()
        .map_err(|e| runtime(format!("{e}: '{fixture}'")))?;
    let raw = fs::read(&path).map_err(runtime)?;
    if raw.len() > 1_000_000 {
        return Err(invalid("Offline provider fixture exceeds its size limit"));
    }
    let responses: Value = serde_json::from_slice(&raw).map_err(|e| invalid(e.to_string()))?;
    let Value::Object(responses) = responses else {
        return Err(invalid(
            "Offline provider fixture must map each subtask to its response",
        ));
    };
    let capabilities: &[&str] = if responses.contains_key("investigate") {
        &["text-proposals", "agentic"]
    } else {
        &["text-proposals"]
    };
    let status = json!({"connection": "connected", "authentication": "offline-fixture",
        "models": [{"model": "fixture"}], "allowance": null, "automatic": true,
        "capabilities": capabilities, "session": "idle"});
    Ok((status, json!({"fixture": path.to_string_lossy()})))
}

/// Builds one provider and asks it what it can do.
fn connect(
    name: &str,
    config: &Value,
    options: &Options,
    environment: &Environment,
) -> Result<Adapter, Fail> {
    let provider = |message: String| Fail::Provider(message);
    if protocol::text_list(&config["disabled"])
        .iter()
        .any(|d| d == name)
    {
        return Err(provider(format!("{name} is disconnected in AutoRouter")));
    }
    let ask = |adapter: &mut dyn Provider| {
        adapter
            .status(true, &mut Discovery)
            .map_err(|error| provider(error.message))
    };
    let (status, mut spec) = match name {
        "openai" => {
            let timeout = Duration::from_secs(options.request_seconds);
            let mut adapter = OpenAi::new(environment.codex.clone(), &options.transport, timeout);
            let spec = json!({"transport": options.transport, "timeout": options.request_seconds,
                              "binary": environment.codex});
            (ask(&mut adapter)?, spec)
        }
        "local" => {
            let url = config["local"]
                .as_str()
                .filter(|u| !u.is_empty())
                .ok_or_else(|| {
                    provider(
                        "Configure a local endpoint with autorouter connect local --url".into(),
                    )
                })?;
            let mut adapter = Local::new(url).map_err(|e| provider(e.message))?;
            let url = loopback_url(url).unwrap_or_default();
            (ask(&mut adapter)?, json!({"url": url}))
        }
        "anthropic" => {
            if config["anthropic_api"] != true || !options.allow_paid {
                return Err(provider(
                    "Anthropic automation requires an authorized API key and explicit paid opt-in"
                        .into(),
                ));
            }
            (ask(&mut Anthropic::from_env())?, json!({}))
        }
        "mock" if options.mock.is_some() => mock(options.mock.as_deref().unwrap_or(""))?,
        _ => {
            return Err(provider(
                "Select an offline provider fixture with --mock".into(),
            ));
        }
    };
    spec["name"] = name.into();
    spec["provider"] = name.into();
    spec["agentic"] = state::agentic_capable(&status).into();
    Ok(Adapter {
        name: name.to_owned(),
        status,
        spec,
    })
}

/// The providers a new task should try to use, in preference order.
fn candidates(
    options: &Options,
    config: &Value,
    include_review: bool,
) -> Result<Vec<String>, Fail> {
    if options.collaborate_with.is_some() && options.collaborate_with == options.provider {
        return Err(invalid("Choose a different provider for collaboration"));
    }
    if options.mode == "manual" && options.provider.is_none() {
        return Err(invalid("Manual mode requires --provider"));
    }
    let local = config["local"].as_str().is_some_and(|u| !u.is_empty());
    let provider = options.provider.as_deref();
    let mut names = vec![provider.unwrap_or("openai").to_owned()];
    if provider.is_none() && options.mode == "eco" && local {
        names.insert(0, "local".into());
    }
    let strategy = options.strategy.as_deref();
    let widen = provider.is_none()
        && (matches!(strategy, Some("delegated" | "parallel" | "consensus"))
            || (options.mode == "auto" && options.file.len() >= 3)
            || (options.mode == "turbo" && options.file.len() > 1)
            || options.mode == "deep");
    if let Some(other) = &options.collaborate_with {
        names.push(other.clone());
    } else if provider != Some("mock") && (options.collaborate || widen) {
        for name in ["local", "openai"] {
            if (name == "openai" || local) && !names.iter().any(|n| n == name) {
                names.push(name.into());
            }
        }
        if options.allow_paid
            && config["anthropic_api"].as_bool() == Some(true)
            && !names.iter().any(|n| n == "anthropic")
        {
            names.push("anthropic".into());
        }
    }
    if (provider.is_none() || options.local_first) && local && !names.iter().any(|n| n == "local") {
        names.push("local".into());
    }
    if include_review && !["auto", "off", "same"].contains(&options.review.as_str()) {
        names.push(options.review.clone());
    }
    Ok(policy::unique(names))
}

fn discover(
    names: &[String],
    options: &Options,
    config: &Value,
    environment: &Environment,
) -> Result<Vec<Adapter>, Fail> {
    let mut adapters = Vec::new();
    for name in names {
        let found = connect(name, config, options, environment).and_then(|adapter| {
            let models = adapter.status["models"]
                .as_array()
                .is_some_and(|m| !m.is_empty());
            if adapter.status["automatic"] != true || !models {
                return Err(Fail::Provider(format!(
                    "{name} lacks an authorized automatic session or model"
                )));
            }
            Ok(adapter)
        });
        match found {
            Ok(adapter) => {
                adapters.push(adapter);
                if name == "openai" && simple(options) {
                    break;
                }
            }
            Err(error) => {
                let pinned = [&options.provider, &options.collaborate_with]
                    .iter()
                    .any(|p| p.as_deref() == Some(name));
                if pinned || names.len() == 1 {
                    return Err(error);
                }
            }
        }
    }
    if !names.is_empty() && adapters.is_empty() {
        return Err(Fail::Provider("No authorized provider is available".into()));
    }
    Ok(adapters)
}

/// A small automatic task needs no further provider once the first one answers.
fn simple(options: &Options) -> bool {
    options.provider.is_none()
        && !options.collaborate
        && options.collaborate_with.is_none()
        && options.mode == "auto"
        && ["auto", "off"].contains(&options.review.as_str())
        && options.strategy.is_none()
        && options.file.len() < 3
        && options.policy.is_none()
        && !options.local_first
        && policy::classify(&options.prompt.join(" "), &options.file).risk == "ordinary"
        && options.resume.is_none()
}

fn flock(path: &Path) -> Result<fs::File, Fail> {
    if let Some(parent) = path.parent() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(runtime)?;
    }
    let file = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)
        .map_err(runtime)?;
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive)
        .map_err(|_| Fail::Provider(format!("{stem} is busy")))?;
    Ok(file)
}

fn task_directory(workspace: &Path, task: &str) -> Result<PathBuf, Fail> {
    if !task_id(task) {
        return Err(invalid("Invalid Fusion task ID"));
    }
    Ok(workspace.join("fusion").join(task))
}

/// The task as the command reports it.
fn report(task: &Task) -> Result<Value, Fail> {
    task.report(super::claude_installed()).map_err(runtime)
}

/// Everything known once a task has been admitted and may run.
struct Admitted {
    task: Task,
    directory: PathBuf,
    adapters: Vec<Adapter>,
    knowledge: Vec<Value>,
}

enum Admission {
    /// The task was already finished.
    Finished(Box<Task>),
    Run(Box<Admitted>, Vec<fs::File>),
}

/// Why an admitted task must run in the compatibility backend, if it must.
fn unsupported(task: &Task) -> Option<&'static str> {
    let truthy = |key: &str| {
        task.rest.get(key).is_some_and(|v| match v {
            Value::Array(a) => !a.is_empty(),
            Value::Object(o) => !o.is_empty(),
            Value::Bool(b) => *b,
            _ => false,
        })
    };
    let strategy = task
        .rest
        .get("strategy")
        .and_then(Value::as_str)
        .unwrap_or("");
    let inspects = strategy == "agentic" || strategy == "diagnostic";
    if !inspects && (truthy("verify_repos") || truthy("repos")) {
        return Some("repository commands outside an agentic task");
    }
    let providers = protocol::text_list(task.rest.get("providers").unwrap_or(&Value::Null));
    if !providers
        .iter()
        .all(|p| ["openai", "anthropic", "local", "mock"].contains(&p.as_str()))
    {
        return Some("unknown provider");
    }
    None
}

fn needs_providers(task: &Task) -> bool {
    task.nodes.is_empty()
        || task.nodes.values().any(|n| {
            ["pending", "running", "blocked"].contains(&n["status"].as_str().unwrap_or(""))
        })
}

fn admit(
    root: &Path,
    mut options: Options,
    config: &Value,
    environment: &Environment,
    harness: &str,
) -> Result<Admission, Stop> {
    let workspace = workspace_dir(root).map_err(runtime)?;
    let mut store = super::open_store(root).map_err(runtime)?;
    let mut locks = Vec::new();
    let mut replaced = None;
    if options.restart {
        let Some(resume) = options.resume.clone() else {
            return Err(invalid("Use --restart with --resume TASK").into());
        };
        locks.push(flock(
            &task_directory(&workspace, &resume)?.join("task.lock"),
        )?);
        let (fresh, old) = state::restart_options(&store, &options)?;
        options = fresh;
        replaced = Some(old);
    }
    let (task, directory, adapters) = if let Some(resume) = options.resume.clone() {
        let directory = task_directory(&workspace, &resume)?;
        locks.push(flock(&directory.join("task.lock"))?);
        let mut task = store.get(&resume).map_err(|e| invalid(e.to_string()))?;
        if matches!(task.status, TaskStatus::Verified | TaskStatus::Reported) {
            return Ok(Admission::Finished(Box::new(task)));
        }
        if task.status == TaskStatus::Superseded {
            let by = task.rest.get("superseded_by").and_then(Value::as_str);
            return Err(invalid(format!(
                "Task {} was restarted as {}; resume that one",
                task.id,
                by.unwrap_or("None")
            ))
            .into());
        }
        policy::require_compatible(&mut task, options.migrate)?;
        let head = task.rest.get("head").or_else(|| task.rest.get("base"));
        if head.and_then(Value::as_str) != Some(repos::revision(root)?.as_str()) {
            return Err(invalid("Repository HEAD changed since the checkpoint").into());
        }
        if let Some(transport) = task.rest.get("transport").and_then(Value::as_str) {
            options.transport = transport.to_owned();
        }
        state::resume_state(&mut task, &options, root)?;
        options.request_seconds = task.rest["limits"]["request_seconds"]
            .as_u64()
            .unwrap_or(120);
        let needed = needs_providers(&task);
        let providers = protocol::text_list(task.rest.get("providers").unwrap_or(&Value::Null));
        let names = if needed {
            providers.clone()
        } else {
            Vec::new()
        };
        let adapters = discover(&names, &options, config, environment)?;
        if let Some(allowances) = task
            .rest
            .get_mut("allowances")
            .and_then(Value::as_object_mut)
        {
            for adapter in &adapters {
                allowances.insert(adapter.name.clone(), adapter.status["allowance"].clone());
            }
        }
        let lead = task
            .rest
            .get("lead")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if needed && !providers.is_empty() && !adapters.iter().any(|a| a.name == lead) {
            let set = |key: &str| task.rest.get(key).is_some_and(|v| !v.is_null());
            if options.provider.is_some()
                || task.rest.get("mode").is_some_and(|m| m == "manual")
                || set("model")
                || set("effort")
            {
                return Err(Fail::Provider(
                    "The pinned lead is unavailable. Select an authorized --provider to resume."
                        .into(),
                )
                .into());
            }
            let review = protocol::text_list(task.rest.get("review_only").unwrap_or(&Value::Null));
            let eligible = adapters.iter().find(|a| !review.contains(&a.name));
            let Some(next) = eligible else {
                return Err(Fail::Provider("No authorized writer is available".into()).into());
            };
            task.rest.insert("lead".into(), next.name.as_str().into());
            task.rest.shift_remove("lead_thread");
            if let Some(route) = task.rest.get_mut("route") {
                route["resumed_with"] = json!([next.name]);
            }
        }
        (task, directory, adapters)
    } else {
        if options.repair || options.retry_incomplete {
            return Err(invalid("Use --resume with --repair or --retry-incomplete").into());
        }
        let (mut objective, receipts) = state::compose_objective(&options)?;
        if objective.is_empty() && options.verify.is_empty() && std::io::stdin().is_terminal() {
            print!("AutoRouter> ");
            std::io::stdout().flush().map_err(runtime)?;
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).map_err(runtime)?;
            objective = line.trim().to_owned();
        }
        if objective.is_empty()
            && (options.verify.is_empty() || !options.file.is_empty() || options.plan_only)
        {
            return Err(invalid(
                "Supply an engineering prompt or a standalone verification command",
            )
            .into());
        }
        if options.plan_only && options.strategy.is_none() && options.graph.is_none() {
            let collaborating = options.collaborate || options.collaborate_with.is_some();
            options.strategy = Some(if collaborating { "delegated" } else { "single" }.into());
        }
        if options.collaborate_with.is_some() {
            options.collaborate = true;
        }
        if options.workspace {
            repos::apply(root, &mut options)?;
        }
        state::apply_budget(&mut options, &objective)?;
        let frontier = !objective.is_empty() && !state::task_intent(&objective, &options).1;
        let (eligible, names) = if frontier {
            (
                candidates(&options, config, false)?,
                candidates(&options, config, true)?,
            )
        } else {
            (Vec::new(), Vec::new())
        };
        let adapters = discover(&names, &options, config, environment)?;
        let statuses: Vec<(String, Value)> = adapters
            .iter()
            .map(|a| (a.name.clone(), a.status.clone()))
            .collect();
        let mut task = state::new_state(
            &state::Request {
                root,
                objective: &objective,
                receipts,
                statuses: &statuses,
                eligible: &eligible,
                harness,
            },
            &options,
            &store,
        )?;
        let directory = task_directory(&workspace, &task.id)?;
        locks.push(flock(&directory.join("task.lock"))?);
        task.rest.insert("created".into(), now().into());
        if let Some(old) = &replaced {
            let usage = totals(old.attempts.iter())["reported_tokens"].clone();
            task.rest.insert(
                "restarted_from".into(),
                json!({"task": old.id, "reported_tokens": usage}),
            );
        }
        // A task that will run elsewhere is recorded only by the backend that runs it.
        if let Some(reason) = unsupported(&task) {
            return Err(Stop::Fallback(reason));
        }
        let route = json!({"route": task.rest.get("route")});
        store.save(&task, "created", &route).map_err(runtime)?;
        if let Some(mut old) = replaced.take() {
            old.status = TaskStatus::Superseded;
            old.rest
                .insert("superseded_by".into(), task.id.as_str().into());
            store
                .save(&old, "superseded", &json!({"by": task.id}))
                .map_err(runtime)?;
        }
        (task, directory, adapters)
    };
    let knowledge = knowledge(root, &workspace, &task, &adapters)?;
    if let Some(reason) = unsupported(&task) {
        return Err(Stop::Fallback(reason));
    }
    // The run reads what is stored; a resumed task has so far been adjusted in memory only.
    store.save(&task, "admitted", &json!({})).map_err(runtime)?;
    Ok(Admission::Run(
        Box::new(Admitted {
            task,
            directory,
            adapters,
            knowledge,
        }),
        locks,
    ))
}

fn knowledge(
    root: &Path,
    workspace: &Path,
    task: &Task,
    adapters: &[Adapter],
) -> Result<Vec<Value>, Fail> {
    let value = |key: &str| task.rest.get(key).unwrap_or(&Value::Null);
    let skills = protocol::text_list(value("skills"));
    let memory = value("memory") == true;
    if adapters.is_empty() || (!memory && skills.is_empty()) {
        return Ok(Vec::new());
    }
    let names: Vec<String> = adapters.iter().map(|a| a.name.clone()).collect();
    let terms: String = value("objective")
        .as_str()
        .unwrap_or("")
        .chars()
        .take(240)
        .collect();
    index::source_context(&index::Grant {
        root,
        workspace,
        providers: &names,
        terms: &terms,
        skills: &skills,
        limit: value("limits")["context_bytes"].as_u64().unwrap_or(0) / 3,
        include_memory: memory,
        revision: value("base").as_str().unwrap_or(""),
    })
}

fn repository() -> Result<PathBuf, Fail> {
    super::repository().map_err(runtime)
}

fn print_json(value: &Value) -> Result<(), Fail> {
    let text = serde_json::to_string_pretty(value).map_err(runtime)?;
    writeln!(std::io::stdout(), "{text}").map_err(runtime)
}

fn printable(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// `shlex.join`.
fn quoted(argv: &[String]) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "@%_-+=:,./".contains(c);
    argv.iter()
        .map(|word| {
            if !word.is_empty() && word.chars().all(safe) {
                word.clone()
            } else {
                format!("'{}'", word.replace('\'', "'\"'\"'"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The terminal summary of a finished command.
fn human(result: &Value) -> String {
    let text = |v: &Value| v.as_str().unwrap_or("").to_owned();
    let mut lines = vec![format!(
        "Fusion {} · {} · {}",
        text(&result["id"]),
        text(&result["status"]),
        text(&result["strategy"])
    )];
    let error = text(&result["error"]);
    if !error.is_empty() {
        lines.push(printable(&error));
    }
    for (name, node) in result["nodes"].as_object().into_iter().flatten() {
        let summary = [&node["handoff"]["summary"], &node["error"], &node["status"]]
            .into_iter()
            .map(text)
            .find(|t| !t.is_empty())
            .unwrap_or_default();
        lines.push(printable(&format!("{name}  {summary}")));
    }
    for receipt in result["verification"].as_array().into_iter().flatten() {
        let label = if receipt["passed"] == true {
            "passed"
        } else {
            "failed"
        };
        let command = quoted(&protocol::text_list(&receipt["argv"]));
        lines.push(printable(&format!(
            "{label}  {command} (exit {})",
            receipt["exit_code"]
        )));
    }
    let mut branches: Map<String, Value> =
        result["branches"].as_object().cloned().unwrap_or_default();
    if branches.is_empty() && !text(&result["branch"]).is_empty() {
        branches.insert("main".into(), result["branch"].clone());
    }
    for (name, branch) in &branches {
        let branch = text(branch);
        let short = branch.strip_prefix("refs/heads/").unwrap_or(&branch);
        lines.push(format!("Verified local branch {short} ({name})"));
    }
    for (name, count) in result["uncommitted"].as_object().into_iter().flatten() {
        lines.push(format!(
            "Note: {count} uncommitted paths in {name} were not visible to this task"
        ));
    }
    if !text(&result["unpublished"]).is_empty() {
        lines.push(text(&result["unpublished"]));
    }
    let tokens = &result["usage_total"]["reported_tokens"];
    let counts: Vec<String> = ["uncached", "cached", "output"]
        .iter()
        .map(|k| match tokens[*k].as_u64() {
            Some(n) => format!("{k} {n}"),
            None => format!("{k} unknown"),
        })
        .collect();
    lines.push(format!("Reported tokens: {}", counts.join(", ")));
    for (name, note) in result["contributions"].as_object().into_iter().flatten() {
        lines.push(printable(&format!("{name}: {}", text(note))));
    }
    for step in protocol::text_list(&result["recovery"]) {
        lines.push(printable(&format!("next: {step}")));
    }
    lines.push(format!(
        "Details via autorouter status --task {}",
        text(&result["id"])
    ));
    lines.join("\n")
}

/// Answers a message that is not a request for work; `None` means schedule it.
fn intent_gate(root: &Path, options: &mut Options) -> Result<Option<Value>, Fail> {
    let text = options.prompt.join(" ").trim().to_owned();
    if options.resume.is_some() || options.task || text.is_empty() || !options.spec.is_empty() {
        return Ok(None);
    }
    // Explicit execution options show that a command line was meant to run.
    let explicit = [
        "--provider",
        "--mode",
        "--max-tokens",
        "--budget",
        "--model",
        "--unrestricted",
        "--max-calls",
        "--context-bytes",
        "--mock",
    ]
    .iter()
    .any(|flag| options.provided.contains(*flag));
    let shaped = !options.file.is_empty()
        || !options.verify.is_empty()
        || options.graph.is_some()
        || options.strategy.is_some()
        || options.plan_only
        || options.collaborate
        || options.collaborate_with.is_some()
        || !options.repo.is_empty()
        || !options.claude.is_empty()
        || options.agent == "on"
        || options.read_only
        || options.diagnostic == "on";
    let kind = intent::classify(&text);
    if (shaped || explicit) && kind == "ambiguous" {
        return Ok(None);
    }
    if kind == "investigation" && !shaped {
        options.read_only = true; // asking to look is not permission to change
    }
    if kind == "engineering" || kind == "investigation" {
        return Ok(None);
    }
    answer(root, &text, kind).map(Some)
}

/// A reply without any frontier provider.
fn answer(root: &Path, text: &str, kind: &str) -> Result<Value, Fail> {
    let (title, body) = match kind {
        "command" => (
            "Command",
            "Commands run in the interactive interface. Type /help to list them.".to_owned(),
        ),
        "status" | "results" => {
            let workspace = workspace_dir(root).map_err(runtime)?;
            let tasks = super::open_store(root)
                .map_err(runtime)?
                .recent(u32::MAX)
                .map_err(runtime)?;
            let live = |task: &Task| {
                task.status == TaskStatus::Running
                    && task_directory(&workspace, &task.id)
                        .and_then(|d| flock(&d.join("task.lock")))
                        .is_err()
            };
            let title = if kind == "status" {
                "Status · no provider call"
            } else {
                "Previous results · no provider call"
            };
            (
                title,
                intent::task_report(tasks, kind == "results", live, now()),
            )
        }
        "ambiguous" => {
            let shown: String = text.trim().chars().take(300).collect();
            (
                "Not started · no provider call",
                format!(
                    "I did not start a task, because this does not clearly ask for work. Rephrase it as an instruction (\"fix ...\", \"inspect ...\"), ask \"status\", or run it exactly as written with `/task` (CLI: `autorouter run --task ...`).\n\nYour message: {shown}"
                ),
            )
        }
        _ => {
            let schema = json!({"type": "object", "properties": {"reply": {"type": "string"}},
                                "required": ["reply"]});
            let local = local_ask(
                &schema,
                "You are the small local assistant inside AutoRouter, a coding harness. Reply briefly. You cannot see tasks, files or results, so never state any. For progress tell the user to ask 'status'; to start work tell them to type /task followed by the request.",
                text,
                160,
            )
            .and_then(|reply| reply["reply"].as_str().map(|r| r.trim().chars().take(800).collect::<String>()))
            .filter(|r| !r.is_empty());
            let fallback = "Ask \"status\" or \"what were the results\" about tasks, give an instruction to start work, or type /help.";
            match local {
                Some(reply) => ("Local model · free", reply),
                None => ("No provider call", fallback.to_owned()),
            }
        }
    };
    Ok(json!({"kind": kind, "title": title, "text": body}))
}

/// A reply to a message that is not a request for work; `None` means schedule it.
pub(super) fn converse(root: &Path, text: &str) -> Result<Option<Value>, Fail> {
    let kind = intent::classify(text);
    if kind == "engineering" || kind == "investigation" {
        return Ok(None);
    }
    answer(root, text, kind).map(Some)
}

/// The intent layer for a bare message: (a reply instead of a task, whether to only look).
pub(super) fn gate(root: &Path, prompt: &str) -> Result<(Option<Value>, bool), Fail> {
    let argv = ["--".to_owned(), prompt.to_owned()];
    let mut options = args::parse(&argv).map_err(Fail::Invalid)?;
    let reply = intent_gate(root, &mut options)?;
    Ok((reply, options.read_only))
}

/// What one provider reports about itself; a probe never fails.
pub(super) fn probe(name: &str, codex: Option<String>) -> Value {
    let unavailable = |error: Option<String>| {
        json!({"connection": "unavailable", "authentication": null, "models": [],
            "allowance": null, "automatic": false,
            "error": error.unwrap_or_else(|| "Provider probe failed".into())})
    };
    let Ok(config) = configuration() else {
        return unavailable(None);
    };
    let disabled = protocol::text_list(&config["disabled"])
        .iter()
        .any(|d| d == name);
    if name == "anthropic" && !disabled && config["anthropic_api"] != true {
        let found = if super::claude_installed() {
            "native-handoff"
        } else {
            "client-unavailable"
        };
        return json!({"connection": found,
            "authentication": "native user-controlled; account state unknown", "models": [],
            "allowance": null, "automatic": false, "capabilities": ["manual-handoff"],
            "session": "external"});
    }
    if name == "mock" {
        return json!({"connection": "offline-fixture-available", "authentication": null,
            "models": [], "allowance": null, "automatic": false, "capabilities": ["fixture"],
            "session": "idle"});
    }
    let Ok(mut options) = args::parse(&[]) else {
        return unavailable(None);
    };
    options.request_seconds = 20;
    // Reading the status of a configured key is free; inference still needs the opt-in.
    options.allow_paid = true;
    let environment = Environment { codex };
    match connect(name, &config, &options, &environment) {
        Ok(adapter) => {
            let mut status = adapter.status;
            if name == "anthropic" {
                status["automatic"] = "requires --allow-paid per task".into();
            }
            status
        }
        Err(Fail::Provider(message)) => unavailable(Some(message)),
        Err(_) => unavailable(None),
    }
}

/// Clears a disconnection after the official client has signed in.
pub(super) fn enable(name: &str) -> Result<(), Fail> {
    edit_providers(|_, disabled| disabled.retain(|p| p != name))
}

/// Records the explicit paid opt-in for Console API use. Each task still needs `--allow-paid`.
pub(super) fn enable_anthropic_api() -> Result<(), Fail> {
    edit_providers(|config, disabled| {
        config["anthropic_api"] = true.into();
        disabled.retain(|p| p != "anthropic");
    })
}

fn edit_providers(change: impl FnOnce(&mut Value, &mut Vec<String>)) -> Result<(), Fail> {
    let path = state_home()?.join("fusion-providers.json");
    let _lock = flock(&path.with_extension("lock"))?;
    let mut config = configuration()?;
    if !config.is_object() {
        config = json!({});
    }
    let mut disabled = protocol::text_list(&config["disabled"]);
    change(&mut config, &mut disabled);
    config["disabled"] = disabled.into();
    super::atomic(&path, config.to_string().as_bytes())
}

/// Records a provider as configured or disconnected. No credential is read or written.
pub(super) fn connection(name: &str, disconnect: bool, url: Option<&str>) -> Result<Value, Fail> {
    let path = state_home()?.join("fusion-providers.json");
    let _lock = flock(&path.with_extension("lock"))?;
    let mut config = configuration()?;
    let mut disabled = protocol::text_list(&config["disabled"]);
    if disconnect {
        disabled.push(name.to_owned());
        disabled.sort();
        disabled.dedup();
    } else {
        match name {
            "local" => {
                let url = url.ok_or_else(|| {
                    invalid("Set --url to an existing literal loopback /v1 endpoint")
                })?;
                let provider = |message: String| Fail::Provider(message);
                let mut adapter = Local::new(url).map_err(|e| provider(e.message))?;
                let status = adapter
                    .status(true, &mut Discovery)
                    .map_err(|e| provider(e.message))?;
                if status["models"].as_array().is_none_or(Vec::is_empty) {
                    return Err(invalid("Local endpoint has no eligible models"));
                }
                config["local"] = loopback_url(url).unwrap_or_default().into();
            }
            "anthropic" => config["anthropic_api"] = false.into(),
            _ => return Err(invalid("Unknown provider")),
        }
        disabled.retain(|p| p != name);
    }
    config["disabled"] = disabled.into();
    super::atomic(&path, config.to_string().as_bytes())?;
    let state = if disconnect {
        "disconnected"
    } else {
        "configured"
    };
    Ok(json!({"provider": name, "state": state}))
}

/// The operator's notes: index status without a query, otherwise the best matches.
pub(super) fn memory(query: &str, folder: &str) -> Result<Value, Fail> {
    let home = PathBuf::from(std::env::var_os("HOME").ok_or_else(|| runtime("HOME is not set"))?);
    let path = std::env::var_os("AUTOROUTER_CONFIG")
        .filter(|v| !v.is_empty())
        .map_or_else(
            || home.join(".config/autorouter/config.json"),
            PathBuf::from,
        );
    let config: Value = match fs::read(&path) {
        Ok(raw) => serde_json::from_slice(&raw).map_err(|e| invalid(e.to_string()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(error) => return Err(runtime(error)),
    };
    if config["embeddings"]
        .as_object()
        .is_some_and(|e| !e.is_empty())
    {
        return Err(invalid(
            "Search with embeddings through autorouter knowledge search",
        ));
    }
    let vault = config["vault"]
        .as_str()
        .map_or_else(|| home.join("Documents/AutoRouter-Brain"), PathBuf::from);
    let database = state_home()?.join("memory.sqlite");
    let mut memory = autorouter_core::memory::Memory::open(&vault, &database).map_err(runtime)?;
    memory.ensure_current().map_err(runtime)?;
    if query.is_empty() {
        return Ok(json!({"status": memory.status().map_err(runtime)?, "matches": []}));
    }
    let matches: Vec<Value> = memory
        .search(query, 6, folder)
        .map_err(runtime)?
        .into_iter()
        .map(|m| {
            let excerpt: String = m["excerpt"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(400)
                .collect();
            json!({"path": m["path"], "excerpt": excerpt})
        })
        .collect();
    Ok(json!({"matches": matches}))
}

/// Excerpts of the operator's notes for one provider, as the workspace grants them.
pub(super) fn notes(root: &Path, provider: &str, query: &str) -> Result<Vec<Value>, Fail> {
    let workspace = workspace_dir(root).map_err(runtime)?;
    let providers = [provider.to_owned()];
    let revision = repos::revision(root)?;
    let data = index::source_context(&index::Grant {
        root,
        workspace: &workspace,
        providers: &providers,
        terms: query,
        skills: &[],
        limit: 24_000,
        include_memory: true,
        revision: &revision,
    })?;
    Ok(data
        .into_iter()
        .filter(|d| d["kind"] == "unverified-obsidian-excerpt")
        .map(|d| {
            let mut note = json!({"path": d["path"], "git_revision": d["git_revision"],
                                      "excerpt": d["text"]});
            for key in ["class", "state", "reason"] {
                if !d[key].is_null() {
                    note[key] = d[key].clone();
                }
            }
            note
        })
        .collect())
}

/// Tracked files that a query is likely about.
pub(super) fn relevant(
    root: &Path,
    project: &super::git::Project,
    query: &str,
) -> Result<Vec<String>, Fail> {
    let workspace = workspace_dir(root).map_err(runtime)?;
    index::relevant_context(&workspace, project, query)
}

/// Excludes other processes from a task while the lock is held.
pub(super) fn task_lock(directory: &Path) -> Result<fs::File, Fail> {
    flock(&directory.join("task.lock"))
}

fn execute(
    root: &Path,
    admitted: Admitted,
    options: &Options,
    harness: &str,
) -> Result<Task, Fail> {
    let Admitted {
        task,
        directory,
        adapters,
        knowledge,
    } = admitted;
    let id = task.id.clone();
    let statuses: Map<String, Value> = adapters
        .iter()
        .map(|a| (a.name.clone(), a.status.clone()))
        .collect();
    let specs: Vec<Value> = adapters.into_iter().map(|a| a.spec).collect();
    super::orchestrate(super::Orchestration {
        root: root.to_owned(),
        directory,
        task,
        statuses: statuses.into(),
        specs,
        knowledge,
        harness: harness.to_owned(),
        quiet: options.quiet,
        split: options.split,
        plan_only: options.plan_only,
    })
    .map_err(runtime)?;
    super::open_store(root)
        .map_err(runtime)?
        .get(&id)
        .map_err(runtime)
}

fn attempt(argv: &[String], environment: &Environment, harness: &str) -> Result<i32, Stop> {
    let options = match args::parse(argv) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("AutoRouter Fusion: {message}");
            return Ok(2);
        }
    };
    let root = repository()?;
    let config = configuration()?;
    let mut options = options;
    let pretty = std::io::stdout().is_terminal() && !options.quiet;
    if let Some(reply) = intent_gate(&root, &mut options)? {
        if pretty {
            println!(
                "{}\n{}",
                reply["title"].as_str().unwrap_or(""),
                reply["text"].as_str().unwrap_or("")
            );
        } else {
            print_json(&reply)?;
        }
        return Ok(0);
    }
    let task = match admit(&root, options.clone(), &config, environment, harness)? {
        Admission::Finished(task) => *task,
        Admission::Run(admitted, locks) => {
            let task = execute(&root, *admitted, &options, harness)?;
            drop(locks);
            task
        }
    };
    let result = report(&task)?;
    if pretty {
        println!("{}", human(&result));
    } else {
        print_json(&result)?;
    }
    let stopped = matches!(task.status, TaskStatus::Paused | TaskStatus::Failed);
    Ok(if stopped { 2 } else { 0 })
}

/// `autorouter run ARGS`.
pub fn command(argv: &[String], environment: &Environment) -> Outcome {
    if std::env::var_os("AUTOROUTER_NATIVE_PROVIDERS").is_some_and(|v| v == "0") {
        return Outcome::Fallback("Python provider adapters were requested");
    }
    if argv.iter().any(|a| a == "-h" || a == "--help") {
        return Outcome::Fallback("command help");
    }
    super::watch_signals();
    let harness = env!("CARGO_PKG_VERSION").replace("-rc.", "rc");
    match attempt(argv, environment, &harness) {
        Ok(code) => Outcome::Done(code),
        Err(Stop::Fallback(reason)) => Outcome::Fallback(reason),
        Err(Stop::Failed(
            Fail::Invalid(message) | Fail::Provider(message) | Fail::Runtime(message),
        )) => {
            eprintln!("AutoRouter Fusion: {message}");
            Outcome::Done(1)
        }
        Err(Stop::Failed(Fail::Interrupted)) => {
            eprintln!("AutoRouter Fusion: Cancelled by operator");
            Outcome::Done(130)
        }
    }
}
