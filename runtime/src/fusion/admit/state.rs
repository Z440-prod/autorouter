//! The task record: how a new one is admitted and how a stored one is adjusted for resume or
//! restart. Ported from `fusion.new_state` and `fusion_cli.resume_state`/`restart_options`.

use super::{
    args::{self, BUDGETS, Options, budget},
    index::{self, Index},
    policy, repos,
};
use crate::fusion::{Fail, git, protocol, workspace_dir};
use autorouter_core::task::{AttemptStatus, Store, Task, TaskStatus};
use serde_json::{Map, Value, json};
use std::{
    io::Read,
    path::{Path, PathBuf},
};

const UNRESTRICTED: [(&str, u64); 4] = [
    ("tokens", 1_000_000_000_000),
    ("calls", 1_000_000),
    ("seconds", 1_000_000_000),
    ("request_seconds", 1800),
];
const AGENT_LIMITS: [(&str, u64); 3] = [("calls", 8), ("seconds", 2400), ("request_seconds", 900)];
const WRITING_ROLES: [&str; 2] = ["implementation", "debugging"];

fn invalid(message: impl Into<String>) -> Fail {
    Fail::Invalid(message.into())
}

fn runtime(error: impl std::fmt::Display) -> Fail {
    Fail::Runtime(error.to_string())
}

/// `(read_only, diagnostic)` for these options.
pub fn task_intent(objective: &str, options: &Options) -> (bool, bool) {
    let shaped = !options.file.is_empty()
        || options.graph.is_some()
        || options.strategy.is_some()
        || options.collaborate
        || options.collaborate_with.is_some()
        || options.plan_only
        || options.mode == "manual"
        || !options.claude.is_empty()
        || options.provider.as_deref() == Some("mock");
    policy::intent(
        objective,
        options.read_only,
        &options.diagnostic,
        shaped && options.diagnostic != "on",
    )
}

/// Open-ended work gets tool-run floors and a profile budget; constrained runs keep their
/// small defaults.
pub fn apply_budget(options: &mut Options, objective: &str) -> Result<(), Fail> {
    if options.budget.as_deref() == Some("unrestricted") {
        if options.allow_paid {
            return Err(invalid(
                "--unrestricted cannot be combined with --allow-paid: paid usage must stay token-bounded",
            ));
        }
        for (key, value) in UNRESTRICTED {
            set_limit(options, key, value);
        }
        options.context_bytes = options.context_bytes.max(1_000_000);
        options.max_objective = args::OBJECTIVE_HARD;
        return Ok(());
    }
    if options.budget.as_deref() == Some("research") && !options.provided.contains("--max-tokens") {
        return Err(invalid(
            "The research budget needs an explicit --max-tokens as your authorization",
        ));
    }
    let shaped = !options.file.is_empty()
        || options.graph.is_some()
        || options.strategy.is_some()
        || options.collaborate_with.is_some()
        || options.collaborate;
    let open_ended = !(shaped || options.plan_only || options.mode == "manual");
    if objective.is_empty()
        || options.agent == "off"
        || options.provider.as_deref() == Some("local")
        || !(open_ended
            || options.agent == "on"
            || !options.repo.is_empty()
            || !options.claude.is_empty())
    {
        return Ok(());
    }
    for (key, floor) in AGENT_LIMITS {
        let flag = match key {
            "calls" => "--max-calls",
            "seconds" => "--max-seconds",
            _ => "--request-seconds",
        };
        if !options.provided.contains(flag) {
            set_limit(options, key, floor);
        }
    }
    if !options.provided.contains("--max-tokens") {
        let profile = options
            .budget
            .as_deref()
            .and_then(budget)
            .or_else(|| budget(&options.mode));
        options.max_tokens = profile.unwrap_or(BUDGETS[1].1);
    }
    Ok(())
}

fn set_limit(options: &mut Options, key: &str, value: u64) {
    match key {
        "tokens" => options.max_tokens = value,
        "calls" => options.max_calls = value,
        "seconds" => options.max_seconds = value,
        _ => options.request_seconds = value,
    }
}

/// One operator-named specification file, whole. Rejects instead of truncating.
fn read_spec(path: &str, limit: u64) -> Result<(String, Value), Fail> {
    let path = repos::expand(path);
    let shown = path.display().to_string();
    let name = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    if !path.is_file() {
        return Err(invalid(format!(
            "Specification {shown} is not a regular file"
        )));
    }
    let mut raw = Vec::new();
    std::fs::File::open(&path)
        .and_then(|file| file.take(limit + 1).read_to_end(&mut raw))
        .map_err(runtime)?;
    if raw.len() as u64 > limit {
        return Err(invalid(format!(
            "Specification {name} exceeds --max-objective {limit} bytes (raise it; hard cap {})",
            args::OBJECTIVE_HARD
        )));
    }
    let receipt = json!({"name": name, "sha256": crate::fusion::sha256(&raw), "bytes": raw.len()});
    let text = String::from_utf8(raw)
        .map_err(|_| invalid(format!("Specification {name} is not UTF-8 text")))?;
    if text.contains('\0') || protocol::secret(&text) {
        return Err(invalid(format!(
            "Specification {name} contains binary or credential-like content"
        )));
    }
    Ok((text, receipt))
}

/// Prompt text plus whole specification files, and the receipts for those files.
pub fn compose_objective(options: &Options) -> Result<(String, Vec<Value>), Fail> {
    let mut objective = options.prompt.join(" ").trim().to_owned();
    let limit = options.max_objective;
    if !(1..=args::OBJECTIVE_HARD).contains(&limit) {
        return Err(invalid(format!(
            "--max-objective must be 1 to {}",
            args::OBJECTIVE_HARD
        )));
    }
    let mut receipts = Vec::new();
    for item in &options.spec {
        let (text, receipt) = read_spec(item, limit)?;
        let digest = receipt["sha256"].as_str().unwrap_or("");
        objective.push_str(&format!(
            "\n\n[Specification file {} · sha256 {} · {} bytes]\n{text}",
            receipt["name"].as_str().unwrap_or(""),
            &digest[..digest.len().min(12)],
            receipt["bytes"]
        ));
        receipts.push(receipt);
    }
    Ok((objective.trim().to_owned(), receipts))
}

fn scope_conflict(files: &[String]) -> bool {
    files.iter().enumerate().any(|(index, name)| {
        files[index + 1..]
            .iter()
            .any(|other| git::scope_conflict(name, other))
    })
}

/// The acceptance files named by the commands, which workers may not edit.
fn protect_verifiers(
    project: &git::Project,
    files: &[String],
    commands: &[Vec<String>],
    protected: &[String],
) -> Result<Vec<String>, Fail> {
    let mut rules: std::collections::BTreeSet<String> = protected.iter().cloned().collect();
    let beneath = |name: &str| {
        let prefix = format!("{name}/");
        files.iter().any(|p| p.starts_with(&prefix))
    };
    for argv in commands {
        for (position, argument) in argv.iter().enumerate().skip(1) {
            // Ordinary script paths, unittest modules and pytest node IDs.
            let name = argument.split("::").next().unwrap_or("");
            let name = index::normalize(name.strip_prefix("/repo/").unwrap_or(name));
            if project.entries.contains_key(&name) || files.contains(&name) || beneath(&name) {
                rules.insert(name);
            }
            if argv[position - 1] == "-m" {
                let parts: Vec<&str> = argument.split('.').collect();
                for end in 1..=parts.len() {
                    let module = parts[..end].join("/");
                    for candidate in [
                        format!("{module}.py"),
                        format!("{module}/__main__.py"),
                        format!("{module}/__init__.py"),
                    ] {
                        if project.entries.contains_key(&candidate) || files.contains(&candidate) {
                            rules.insert(candidate);
                        }
                    }
                }
            }
        }
    }
    let rules: Vec<String> = rules.into_iter().collect();
    if files.iter().any(|p| git::protected(p, &rules)) {
        return Err(invalid(
            "A writable path is protected by the acceptance criteria",
        ));
    }
    if scope_conflict(files) {
        return Err(invalid("Writable files have overlapping path ownership"));
    }
    Ok(rules)
}

pub struct Request<'a> {
    pub root: &'a Path,
    pub objective: &'a str,
    pub receipts: Vec<Value>,
    /// Discovered providers in discovery order with their status.
    pub statuses: &'a [(String, Value)],
    /// Providers that may own edits.
    pub eligible: &'a [String],
    pub harness: &'a str,
}

pub fn agentic_capable(status: &Value) -> bool {
    status["capabilities"]
        .as_array()
        .is_some_and(|c| c.iter().any(|c| c == "agentic"))
}

pub fn new_state(request: &Request, options: &Options, store: &Store) -> Result<Task, Fail> {
    let (root, objective) = (request.root, request.objective);
    let size = objective.len() as u64;
    let limit = options.max_objective;
    if protocol::secret(objective) {
        return Err(invalid("Prompt contains credential-like content"));
    }
    if size > limit {
        return Err(invalid(format!(
            "Prompt is {size} bytes; --max-objective is {limit} (hard cap 1048576). Nothing was truncated."
        )));
    }
    // The objective travels in every provider prompt: it must fit both budgets.
    if size + 8192 > options.context_bytes {
        return Err(invalid(format!(
            "Prompt is {size} bytes but --context-bytes is {}; raise it to at least {} (max 1000000). Nothing was truncated.",
            options.context_bytes,
            size + 16_384
        )));
    }
    if (size / 3) as f64 > options.max_tokens as f64 * 0.6 {
        return Err(invalid(format!(
            "Prompt needs about {} tokens per call; --max-tokens is {}. Raise it to at least {}.",
            size / 3,
            options.max_tokens,
            ((size / 3) as f64 / 0.6) as u64 + 1
        )));
    }
    let base = repos::revision(root)?;
    let project = git::Project::new(root, &base)?;
    let files = policy::unique(options.file.iter().cloned());
    if files.len() > 16 || options.context.len() > 16 || options.verify.len() > 6 {
        return Err(invalid(
            "Too many edit paths, context files or verification commands",
        ));
    }
    if options.verify.iter().any(|argv| {
        protocol::encode(&json!(argv)).len() > 4000 || argv.iter().any(|w| protocol::secret(w))
    }) {
        return Err(invalid(
            "Verification command exceeds its size limit or contains credential-like text",
        ));
    }
    let protect = protect_verifiers(&project, &files, &options.verify, &options.protect)?;
    for path in &files {
        project.read(path)?;
        if git::protected(path, &protect) {
            return Err(invalid(format!("{path} is protected from worker edits")));
        }
    }
    let workspace = workspace_dir(root).map_err(runtime)?;
    let mut context = policy::unique(options.context.iter().cloned());
    if !objective.is_empty() && options.share_relevant {
        context.extend(index::relevant_context(&workspace, &project, objective)?);
        context = policy::unique(context);
        context.truncate(16);
    }
    for path in &context {
        project.read(path)?;
    }
    if !files.is_empty() && options.verify.is_empty() && !options.plan_only {
        return Err(invalid(
            "Supply an independent --verify command when requesting edits",
        ));
    }
    let mut plan = Value::Null;
    if let Some(path) = &options.graph {
        let mut raw = Vec::new();
        std::fs::File::open(path)
            .and_then(|file| file.take(16_001).read_to_end(&mut raw))
            .map_err(|e| runtime(format!("{e}: '{path}'")))?;
        if raw.len() > 16_000 {
            return Err(invalid("Task graph exceeds its size limit"));
        }
        let text = String::from_utf8(raw).map_err(|e| invalid(e.to_string()))?;
        plan = protocol::decode(&text, &protocol::plan_schema())?;
        protocol::graph(&plan, &files, &protect)?;
    }
    let planned = !plan.is_null();
    let names: Vec<String> = request.statuses.iter().map(|s| s.0.clone()).collect();
    let status = |name: &str| {
        request
            .statuses
            .iter()
            .find(|s| s.0 == name)
            .map_or(&Value::Null, |s| &s.1)
    };
    let writers: Vec<String> = names
        .iter()
        .filter(|p| request.eligible.contains(p))
        .cloned()
        .collect();
    let (read_only, diagnostic) = task_intent(objective, options);
    if read_only && !files.is_empty() {
        return Err(invalid(
            "The objective prohibits source changes but --file/--read-only conflict: remove the edit paths",
        ));
    }
    if read_only
        && options
            .claude
            .iter()
            .any(|c| WRITING_ROLES.contains(&c.as_str()))
    {
        return Err(invalid(
            "A read-only task cannot assign a Claude role that edits files",
        ));
    }
    if !objective.is_empty() && writers.is_empty() && !diagnostic {
        return Err(Fail::Provider("No authorized writer is available".into()));
    }
    let mut profile = policy::classify(objective, &files);
    if options.mode != "manual"
        && !options.no_local_assist
        && options.provider.as_deref() != Some("mock")
    {
        refine_labels(&mut profile, objective);
    }
    let routing = policy::load_policy(options.policy.as_deref())?;
    let mut limits = json!({
        "tokens": options.max_tokens, "calls": options.max_calls, "seconds": options.max_seconds,
        "request_seconds": options.request_seconds, "jobs": options.jobs,
        "output": options.max_output, "context_bytes": options.context_bytes});
    if options.budget.as_deref() == Some("unrestricted") {
        limits["unrestricted"] = true.into();
    }
    let groups = if files.len() > 1 {
        Some(Index::load(&workspace, &project)?.components(&files))
    } else {
        None
    };
    let (mut strategy, mut rationale) = if diagnostic {
        let source = "read-only diagnostic: deterministic tools, no frontier call";
        (
            "diagnostic".to_owned(),
            Map::from_iter([("source".to_owned(), json!(source))]),
        )
    } else {
        policy::select_strategy(
            &policy::Choice {
                mode: &options.mode,
                explicit: options.strategy.as_deref(),
                collaboration: options.collaborate,
                files: files.len(),
                graph: planned,
                providers: writers.len(),
                policy: &routing,
                calls: options.max_calls,
                tokens: options.max_tokens,
                output: options.max_output,
                groups: groups.as_ref().map(Vec::len),
                size: size as usize,
            },
            &profile,
        )
    };
    if strategy == "consensus" && (names.len() < 2 || !files.is_empty() || planned) {
        return Err(invalid(
            "Consensus requires two authorized providers and a read-only task",
        ));
    }
    if names.len() < 2 && strategy == "parallel" && !planned {
        return Err(invalid(
            "Parallel requires independent providers or a supplied task graph",
        ));
    }
    let history = Task {
        id: String::new(),
        status: TaskStatus::New,
        attempts: Vec::new(),
        nodes: Map::new(),
        rest: Map::from_iter([
            ("task_profile".to_owned(), profile.json()),
            ("strategy".into(), json!(strategy)),
            ("transport".into(), json!(options.transport)),
            ("harness".into(), json!(request.harness)),
        ]),
    };
    let mut priorities: Vec<(String, f64)> = Vec::new();
    for provider in &writers {
        let prior = routing
            .get("provider_prior")
            .and_then(|p| p[provider.as_str()].as_f64())
            .unwrap_or(0.0);
        let rows = store
            .route_history(&history, provider, "implementation")
            .map_err(runtime)?;
        let ids = protocol::text_list(&Value::Array(
            status(provider)["models"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|m| m["model"].clone())
                .collect(),
        ));
        let mut observed = std::collections::BTreeMap::new();
        for row in &rows {
            if let (Some(model), Some(verified), Some(task)) = (
                row["model"].as_str(),
                row["verified"].as_bool(),
                row["task_id"].as_str().filter(|t| !t.is_empty()),
            ) && ids.iter().any(|i| i == model)
            {
                observed.insert(task.to_owned(), verified);
            }
        }
        let passed = observed.values().filter(|v| **v).count() as f64;
        let count = observed.len() as f64;
        let priority = if observed.len() >= 8 {
            (3.0 + passed) / (4.0 + count) + prior / (1.0 + count)
        } else {
            0.75 + prior
        };
        priorities.push((provider.clone(), priority));
    }
    let priority = |p: &str| {
        let score = priorities.iter().find(|x| x.0 == p).map_or(0.0, |x| x.1);
        (score, p == "local" && options.mode == "eco", p == "openai")
    };
    let mut order = writers.clone();
    order.sort_by(|a, b| {
        priority(b)
            .partial_cmp(&priority(a))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut lead = if diagnostic {
        Some("deterministic".to_owned())
    } else {
        options.provider.clone().or_else(|| order.first().cloned())
    };
    let front = |order: &mut Vec<String>, lead: &str| {
        order.retain(|p| p != lead);
        order.insert(0, lead.to_owned());
    };
    if options.local_first && lead.as_deref() == Some("local") && options.provider.is_none() {
        let other = order.iter().find(|p| *p != "local").cloned();
        lead = other.or(lead);
        if let Some(lead) = &lead {
            front(&mut order, lead);
        }
    }
    let mut extra = repos::specs(&options.repo, root)?;
    let state_root = workspace
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| runtime("Invalid state directory"))?;
    let toolchains = repos::toolchains(&options.toolchain, &extra, state_root)?;
    let mut verify_repos = Map::new();
    for (name, commands) in repos::scoped(&options.verify_in, &extra, true)? {
        let split: Result<Vec<_>, _> = commands.iter().map(|c| args::split(c)).collect();
        verify_repos.insert(name, json!(split.map_err(invalid)?));
    }
    let claude = policy::unique(options.claude.iter().cloned());
    let capable: Vec<String> = order
        .iter()
        .filter(|p| agentic_capable(status(p)))
        .cloned()
        .collect();
    // Open-ended work is structural: the operator named no files, graph or collaboration shape.
    let open_ended = !(!files.is_empty()
        || planned
        || options.strategy.is_some()
        || options.collaborate
        || options.plan_only
        || options.mode == "manual");
    if !objective.is_empty()
        && !diagnostic
        && options.agent != "off"
        && (options.agent == "on" || !extra.is_empty() || open_ended)
    {
        let usable = options
            .provider
            .as_ref()
            .is_none_or(|p| capable.contains(p));
        if let Some(first) = capable.first().filter(|_| usable) {
            let chosen = options.provider.clone().unwrap_or_else(|| first.clone());
            front(&mut order, &chosen);
            lead = Some(chosen);
            strategy = "agentic".into();
            let source = "open-ended objective: exploration through mediated repository tools";
            rationale = Map::from_iter([("source".to_owned(), json!(source))]);
            profile.difficulty = "high";
        } else if options.agent == "on" || !extra.is_empty() {
            return Err(Fail::Provider(
                "No authorized agentic provider is available".into(),
            ));
        }
    }
    let review_only: Vec<String> = names
        .iter()
        .filter(|p| !writers.contains(p))
        .cloned()
        .collect();
    for provider in &review_only {
        if !order.contains(provider) {
            order.push(provider.clone());
        }
    }
    let recorded = if objective.is_empty() {
        "deterministic".to_owned()
    } else {
        strategy.clone()
    };
    let inspects = strategy == "agentic" || strategy == "diagnostic";
    if !inspects && (!claude.is_empty() || !verify_repos.is_empty()) {
        return Err(invalid(
            "--claude and --verify-in apply to agentic tasks; omit --file/--strategy or use --agent on",
        ));
    }
    let id = task_id()?;
    let tracked = project.entries.len();
    let mut base = base;
    let mut record = Map::new();
    record.insert("orchestration".into(), policy::ORCHESTRATION.into());
    record.insert("read_only".into(), read_only.into());
    if inspects {
        let store_dir = workspace.join("snapshots").join(&id);
        let main = repos::pin(
            repos::MAIN,
            root,
            &options.dirty,
            &store_dir.join(repos::MAIN),
        )?;
        for (name, item) in extra.iter_mut() {
            let path = PathBuf::from(item["path"].as_str().unwrap_or(""));
            *item = Value::Object(repos::pin(
                name,
                &path,
                &options.dirty,
                &store_dir.join(name),
            )?);
        }
        base = main["base"].as_str().unwrap_or("").to_owned();
        for key in ["head", "source", "uncommitted", "dirty_mode"] {
            record.insert(key.into(), main[key].clone());
        }
        let profile_name = if budget(&options.mode).is_some() {
            options.mode.as_str()
        } else {
            "auto"
        };
        record.insert(
            "budget".into(),
            json!({"profile": options.budget.as_deref().unwrap_or(profile_name),
                   "limit": options.max_tokens, "used": 0}),
        );
    }
    let mut route = Map::from_iter([
        ("lead".to_owned(), json!(lead)),
        ("providers".into(), json!(order)),
        (
            "writer_scores".into(),
            Value::Object(
                priorities
                    .iter()
                    .map(|(k, v)| (k.clone(), json!(v)))
                    .collect(),
            ),
        ),
    ]);
    route.extend(rationale);
    route.insert("tracked_files".into(), tracked.into());
    let allowances: Map<String, Value> = order
        .iter()
        .map(|p| (p.clone(), status(p)["allowance"].clone()))
        .collect();
    let checked: Result<Vec<&String>, Fail> = protect
        .iter()
        .map(|p| git::check_path(p).map(|()| p))
        .collect();
    let Value::Object(rest) = json!({
        "toolchains": toolchains, "verify_repos": verify_repos, "claude": claude,
        "local_first": options.local_first, "base": base, "objective": objective,
        "mode": options.mode, "model": options.model, "peer_model": options.peer_model,
        "strategy": recorded, "route": route, "policy": routing,
        "policy_version": autorouter_core::task::POLICY_VERSION, "task_profile": profile.json(),
        "harness": request.harness, "review_policy": options.review, "review_only": review_only,
        "effort": options.effort, "full_context": options.full_context, "lead": lead,
        "providers": order, "transport": options.transport, "files": files, "context": context,
        "limits": limits, "protect": checked?, "verify": options.verify, "graph": plan,
        "explicit_context": options.context,
        "decomposition": groups.map(|g| json!({"groups": g})), "objective_bytes": size,
        "memory": options.memory || deeper(objective), "skills": options.skill,
        "specs": request.receipts,
        "repos": extra, "agent_allowed": options.agent != "off", "allowances": allowances,
    }) else {
        return Err(runtime("Invalid task record"));
    };
    record.extend(rest);
    if crate::context::enabled() {
        record.insert(
            "context_policy".into(),
            json!({"version": autorouter_core::context::VERSION,
                "depth": crate::context::depth(objective)}),
        );
    }
    Ok(Task {
        id,
        status: TaskStatus::New,
        attempts: Vec::new(),
        nodes: Map::new(),
        rest: record,
    })
}

/// 24 random hexadecimal digits.
fn task_id() -> Result<String, Fail> {
    let mut bytes = [0_u8; 12];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(runtime)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// An already-running local model may add one category; it never removes any.
fn refine_labels(profile: &mut policy::Profile, objective: &str) {
    let categories = policy::categories();
    let head: String = objective.chars().take(2000).collect();
    let schema = json!({"type": "object", "properties": {"category": {"enum": categories}},
                        "required": ["category"]});
    let instruction = format!(
        "Classify the engineering task into exactly one category. Categories: {}",
        categories.join(", ")
    );
    let Some(reply) = super::local_ask(&schema, &instruction, &head, 24) else {
        return;
    };
    let Some(added) = reply["category"]
        .as_str()
        .filter(|c| categories.contains(c))
    else {
        return;
    };
    if !profile.labels.iter().any(|l| l == added) {
        profile.labels.push(added.into());
        profile.labels.sort();
    }
    profile.assist = Some(added.into());
    if policy::risky(&profile.labels) {
        (profile.difficulty, profile.risk) = ("high", "high");
    }
}

fn number(value: &Value) -> u64 {
    value.as_u64().unwrap_or(0)
}

fn flagged(options: &Options, flag: &str) -> bool {
    options.provided.contains(flag)
}

/// Applies the operator's resume flags to a stored task, in memory.
pub fn resume_state(task: &mut Task, options: &Options, root: &Path) -> Result<(), Fail> {
    let mut limits = task
        .rest
        .get("limits")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let mut previous = number(&limits["tokens"]);
    for (flag, key, value) in [
        ("--max-calls", "calls", options.max_calls),
        ("--max-seconds", "seconds", options.max_seconds),
        ("--max-tokens", "tokens", options.max_tokens),
        ("--max-output", "output", options.max_output),
        (
            "--request-seconds",
            "request_seconds",
            options.request_seconds,
        ),
        ("--jobs", "jobs", options.jobs),
        ("--context-bytes", "context_bytes", options.context_bytes),
    ] {
        if flagged(options, flag) {
            limits[key] = value.into();
        }
    }
    let chosen = options.budget.as_deref();
    if flagged(options, "--unrestricted")
        || (flagged(options, "--budget") && chosen == Some("unrestricted"))
    {
        for (key, value) in UNRESTRICTED {
            limits[key] = value.into();
        }
        limits["unrestricted"] = true.into();
        previous = number(&limits["tokens"]); // recorded per-phase caps stay as they are
    } else if flagged(options, "--budget")
        && let Some(chosen) = chosen
        && (budget(chosen).is_some() || chosen == "research")
    {
        let unrestricted = limits
            .as_object_mut()
            .and_then(|l| l.shift_remove("unrestricted"))
            .is_some_and(|v| v == true);
        if unrestricted {
            for (key, _) in UNRESTRICTED {
                let floor = AGENT_LIMITS.iter().find(|a| a.0 == key).map(|a| a.1);
                limits[key] = floor.unwrap_or(BUDGETS[1].1).into();
            }
            previous = number(&limits["tokens"]);
        }
        if !flagged(options, "--max-tokens")
            && let Some(tokens) = budget(chosen)
        {
            limits["tokens"] = tokens.into();
        }
    }
    let limit = number(&limits["tokens"]);
    if limit != previous
        && previous > 0
        && let Some(phases) = task
            .rest
            .get_mut("policy")
            .and_then(|p| p.get_mut("phase_tokens"))
            .and_then(Value::as_object_mut)
    {
        // Consumed usage is untouched; per-phase caps keep their share of the task budget.
        for value in phases.values_mut() {
            let scaled = u128::from(number(value)) * u128::from(limit) / u128::from(previous);
            *value = (scaled as u64).into();
        }
    }
    task.rest.insert("limits".into(), limits);
    let used: u64 = task
        .attempts
        .iter()
        .filter(|a| a.provider != "local")
        .map(|a| a.accounted())
        .sum();
    let strategy = task
        .rest
        .get("strategy")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if options.retry_incomplete && strategy != "diagnostic" && used >= limit {
        let next = used + 50_000;
        return Err(invalid(format!(
            "The task already used {used} reported tokens of {limit}; resume with --max-tokens {next} or more (/limits tokens={next})"
        )));
    }
    let empty = |v: Option<&Value>| v.and_then(Value::as_object).is_none_or(Map::is_empty);
    let repos_map = task
        .rest
        .get("repos")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if !options.toolchain.is_empty() || empty(task.rest.get("toolchains")) {
        let mut specs = options.toolchain.clone();
        if specs.is_empty() {
            let saved = repos::saved(root)?;
            for (name, items) in saved["toolchains"].as_object().into_iter().flatten() {
                specs.extend(
                    protocol::text_list(items)
                        .iter()
                        .map(|s| format!("{name}={s}")),
                );
            }
        }
        if !specs.is_empty() {
            let workspace = workspace_dir(root).map_err(runtime)?;
            let state_root = workspace
                .parent()
                .and_then(Path::parent)
                .ok_or_else(|| runtime("Invalid state directory"))?;
            let chosen = repos::toolchains(&specs, &repos_map, state_root)?;
            task.rest.insert("toolchains".into(), chosen.into());
        }
    }
    let lead = task
        .rest
        .get("lead")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if let Some(provider) = &options.provider
        && *provider != lead
        && strategy != "diagnostic"
    {
        if !options.retry_incomplete {
            return Err(invalid("Changing providers requires --retry-incomplete"));
        }
        let mut providers = vec![provider.clone()];
        if let Some(other) = options.collaborate_with.as_ref().filter(|o| *o != provider) {
            providers.push(other.clone());
        }
        task.rest.insert("lead".into(), provider.as_str().into());
        task.rest.shift_remove("lead_thread");
        task.rest.insert("review_only".into(), json!([]));
        task.rest.insert("providers".into(), json!(providers));
        task.rest.insert("model".into(), json!(options.model));
        task.rest
            .insert("peer_model".into(), json!(options.peer_model));
        if let Some(route) = task.rest.get_mut("route") {
            route["resumed_with"] = json!(providers);
        }
    }
    let unfinished = matches!(
        task.status,
        TaskStatus::Running | TaskStatus::Paused | TaskStatus::Failed
    );
    if !options.retry_incomplete && unfinished {
        return Err(invalid(
            "Use --retry-incomplete to authorize retries of unfinished calls or verification",
        ));
    }
    if options.policy.is_some() {
        let routing = policy::load_policy(options.policy.as_deref())?;
        task.rest.insert("policy".into(), routing.into());
    }
    let tokens = task.rest["limits"]["tokens"].clone();
    if let Some(budget) = task.rest.get_mut("budget") {
        budget["limit"] = tokens;
    }
    if let Some(model) = &options.model {
        task.rest.insert("model".into(), model.as_str().into());
    }
    if let Some(effort) = &options.effort {
        task.rest.insert("effort".into(), effort.as_str().into());
    }
    if flagged(options, "--review") {
        task.rest
            .insert("review_policy".into(), options.review.as_str().into());
    }
    if flagged(options, "--full-context") {
        task.rest
            .insert("full_context".into(), options.full_context.into());
    }
    if let Some(wanted) = options.strategy.as_ref().filter(|s| **s != strategy) {
        let graphed = task.rest.get("graph").is_some_and(|g| !g.is_null());
        if !options.retry_incomplete || !task.nodes.is_empty() || graphed {
            return Err(invalid(
                "Strategy can only change before an unsuccessful model plan is accepted",
            ));
        }
        let providers = task
            .rest
            .get("providers")
            .map_or(0, |p| protocol::text_list(p).len());
        let files = task
            .rest
            .get("files")
            .map_or(0, |p| protocol::text_list(p).len());
        if wanted == "consensus" && (providers < 2 || files > 0) {
            return Err(invalid(
                "Consensus requires two authorized providers and a read-only task",
            ));
        }
        if let Some(route) = task.rest.get_mut("route") {
            route["resumed_strategy"] = wanted.as_str().into();
        }
        task.rest.insert("strategy".into(), wanted.as_str().into());
    }
    if options.retry_incomplete {
        task.rest
            .insert("phase_epoch".into(), task.attempts.len().into());
        task.rest.shift_remove("error");
        for attempt in &mut task.attempts {
            if matches!(
                attempt.status,
                AttemptStatus::Active | AttemptStatus::Received
            ) {
                attempt.status = AttemptStatus::Lost;
            }
        }
        let attempts = &task.attempts;
        for node in task.nodes.values_mut() {
            if !["running", "blocked"].contains(&node["status"].as_str().unwrap_or("")) {
                continue;
            }
            let last = attempts
                .iter()
                .rev()
                .find(|a| a.rest.get("node") == Some(&node["id"]));
            if let Some(last) = last
                && last.status == AttemptStatus::Cancelled
                && let Some(thread) = last
                    .rest
                    .get("thread")
                    .filter(|t| t.as_str().is_some_and(|t| !t.is_empty()))
            {
                node["resume"] = thread.clone();
                node["resume_provider"] = last.provider.as_str().into();
            }
            node["status"] = "pending".into();
            if let Some(node) = node.as_object_mut() {
                node.shift_remove("error");
                node.shift_remove("handoff");
            }
        }
    }
    if options.repair {
        repair(task, options)?;
    }
    Ok(())
}

fn repair(task: &mut Task, options: &Options) -> Result<(), Fail> {
    let candidate = task.rest.get("integration").cloned().unwrap_or_default();
    let changed = protocol::text_list(&candidate["changed"]);
    let failed = task
        .rest
        .get("verification")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|r| r["passed"] != true && r["revision"] == candidate["commit"]);
    let spent = task
        .rest
        .get("failed_candidate")
        .is_some_and(|c| !c.is_null());
    if !options.retry_incomplete
        || spent
        || candidate.is_null()
        || changed.is_empty()
        || task.status != TaskStatus::Failed
        || !failed
    {
        return Err(invalid(
            "One repair is available for a changed candidate that failed verification",
        ));
    }
    if let Some(candidate) = task.rest.shift_remove("integration") {
        task.rest.insert("failed_candidate".into(), candidate);
    }
    let objective = task.rest.get("objective").cloned().unwrap_or_default();
    task.nodes.insert(
        "repair".into(),
        json!({"id": "repair", "objective": objective, "files": changed,
               "depends_on": [], "status": "pending"}),
    );
    Ok(())
}

/// Fresh-run options carrying the old task's objective and grants; anything given now wins.
pub fn restart_options(store: &Store, options: &Options) -> Result<(Options, Task), Fail> {
    let id = options.resume.as_deref().unwrap_or("");
    let old = store.get(id).map_err(|e| invalid(e.to_string()))?;
    if matches!(
        old.status,
        TaskStatus::Verified | TaskStatus::Reported | TaskStatus::Superseded
    ) {
        return Err(invalid(format!(
            "Task {} is {}; there is nothing to restart",
            old.id,
            old.status.as_str()
        )));
    }
    let value = |key: &str| old.rest.get(key).unwrap_or(&Value::Null);
    let list = |key: &str| protocol::text_list(value(key));
    let mut fresh = options.clone();
    fresh.resume = None;
    (
        fresh.restart,
        fresh.retry_incomplete,
        fresh.repair,
        fresh.migrate,
    ) = (false, false, false, false);
    let objective = value("objective").as_str().unwrap_or("").to_owned();
    let size = objective.len() as u64;
    fresh.prompt = vec![objective];
    fresh.spec = Vec::new();
    fresh.max_objective = fresh.max_objective.max(size);
    fresh.context_bytes = fresh.context_bytes.max(size + 16_384);
    let keep = |current: &mut Vec<String>, stored: Vec<String>| {
        if current.is_empty() {
            *current = stored;
        }
    };
    keep(&mut fresh.file, list("files"));
    keep(&mut fresh.context, list("explicit_context"));
    keep(&mut fresh.claude, list("claude"));
    if fresh.verify.is_empty() {
        fresh.verify = value("verify")
            .as_array()
            .into_iter()
            .flatten()
            .map(protocol::text_list)
            .collect();
    }
    let entries = |key: &str| value(key).as_object().cloned().unwrap_or_default();
    keep(
        &mut fresh.repo,
        entries("repos")
            .iter()
            .map(|(n, r)| format!("{n}={}", r["path"].as_str().unwrap_or("")))
            .collect(),
    );
    keep(
        &mut fresh.toolchain,
        entries("toolchains")
            .iter()
            .flat_map(|(n, items)| {
                protocol::text_list(items)
                    .into_iter()
                    .map(move |s| format!("{n}={s}"))
            })
            .collect(),
    );
    let mode = value("dirty_mode").as_str().unwrap_or("");
    if fresh.dirty == "ask" && ["snapshot", "committed"].contains(&mode) {
        fresh.dirty = mode.into();
    }
    if !flagged(options, "--max-tokens") && !list("files").is_empty() {
        fresh.max_tokens = number(&value("limits")["tokens"]);
        fresh.provided.insert("--max-tokens".into());
    }
    if value("limits")["unrestricted"] == true
        && !flagged(options, "--budget")
        && !flagged(options, "--unrestricted")
    {
        fresh.budget = Some("unrestricted".into());
    }
    fresh.workspace = true;
    Ok((fresh, old))
}

/// Whether the policy asks for retrieval by default. It still reads nothing without the
/// workspace grant, which `source_context` checks.
fn deeper(objective: &str) -> bool {
    crate::context::enabled() && crate::context::depth(objective) != "quick"
}
