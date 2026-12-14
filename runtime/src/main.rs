mod jobs;
mod maintenance;
mod relay;

use autorouter_runtime::{context, fusion, registry, routing, rpc};

use autorouter_core::{State, graph, mcp, memory, watch};
use registry::{Catalog, Preferences, included_only, usage_view};
use rpc::{Result, Rpc};
use serde_json::{Value, json};
use std::env;
use std::os::unix::{fs::PermissionsExt, process::CommandExt};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;
use tokio::io::AsyncReadExt;

const UNIT: &str = "autorouter-velocity.service";
const BASE_URL: &str = "https://chatgpt.com/backend-api/";
const PREFS: &str = "preferences.json";
const CATALOG: &str = "openai-models.json";
const WORKSPACE_PROFILE: &str = "autorouter-workspace";
const HELP: &str = "\
AutoRouter Velocity
  autorouter [native] [PROMPT]          Open the native Codex terminal
  autorouter resume [SESSION]          Resume a saved Codex session
  autorouter models [refresh]          Show the authenticated provider catalog
  autorouter auto                       Enable adaptive model selection
  autorouter route [history|explain]    Inspect routing decisions
  autorouter model [ID|auto]           Show or choose the launch model
  autorouter effort [EFFORT|auto]       Show or choose the reasoning effort
  autorouter speed [standard|TIER]     Show or choose the advertised service tier
  autorouter usage                      Read ChatGPT rate-limit windows
  autorouter login [status]|logout      Manage native ChatGPT authentication
  autorouter code [on|off|inspect ID]   Manage native Code Mode
  autorouter delegation [off|auto|on]   Choose whether tasks may use sub-agents
  autorouter persist [on|off]           Manage the private local App Server
  autorouter daemon [enable|disable]    Configure service startup
  autorouter jobs                       List sessions loaded in the local App Server
  autorouter attach SESSION             Open a session on the local App Server
  autorouter detach                     Show how to disconnect the terminal
  autorouter pause|stop SESSION        Pause a goal and interrupt its active turn
  autorouter fusion                     Open the Fusion multi-provider terminal
  autorouter run ...                    Run a managed Fusion task
  autorouter job add|list|show|pause|resume|cancel|clear
                                        Manage authorized background jobs
  autorouter graph status|refresh|query Manage the local code graphs
  autorouter context status|audit     The always-on context policy (inspect, refresh, install, on, off)
";

fn home() -> Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("HOME is unset".into())
}

fn state() -> Result<State> {
    let path = env::var_os("XDG_STATE_HOME")
        .filter(|value| !value.is_empty())
        .map_or_else(
            || Ok::<_, Box<dyn std::error::Error>>(home()?.join(".local/state")),
            |p| Ok(PathBuf::from(p)),
        )?;
    if !path.is_absolute() {
        return Err("XDG_STATE_HOME must be absolute".into());
    }
    State::open(path.join("autorouter/velocity"))
}

fn socket() -> Option<PathBuf> {
    env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|path| path.join("autorouter-velocity/app-server.sock"))
}

fn engine() -> Result<PathBuf> {
    let path = match env::var_os("AUTOROUTER_VELOCITY_CODEX") {
        Some(path) => PathBuf::from(path),
        None => home()?.join(".local/lib/autorouter/runtime-codex-0.177.4/bin/codex"),
    };
    if !path.is_absolute() {
        return Err("The Codex executable path must be absolute".into());
    }
    // Bubblewrap re-execs the physical binary even when Codex was started through a symlink.
    let path = path.canonicalize().map_err(|error| {
        format!(
            "Cannot resolve the Codex executable {} ({error})",
            path.display()
        )
    })?;
    let metadata = path.metadata()?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        return Err(format!("The Codex executable is unavailable at {}", path.display()).into());
    }
    Ok(path)
}

fn apply_engine_env(command: &mut Command) {
    for name in [
        "OPENAI_API_KEY",
        "CODEX_API_KEY",
        "OPENAI_BASE_URL",
        "CODEX_ACCESS_TOKEN",
        "AUTOROUTER_ENABLED",
        "AUTOROUTER_PIN_MODEL",
        "AUTOROUTER_PIN_EFFORT",
    ] {
        command.env_remove(name);
    }
}

fn subscription_config(config: &Value) -> Result<()> {
    if config["model_provider"]
        .as_str()
        .is_some_and(|id| id != "openai")
        || !config["openai_base_url"].is_null()
        || !config["model_providers"]["openai"].is_null()
        || config["chatgpt_base_url"].as_str().is_some_and(|url| {
            url != BASE_URL && url.trim_end_matches('/') != BASE_URL.trim_end_matches('/')
        })
    {
        return Err("This workspace selects a different provider or endpoint. Use Fusion for explicit provider selection.".into());
    }
    if !config["sandbox_mode"].is_null() || !config["sandbox_workspace_write"].is_null() {
        return Err("Legacy sandbox settings would override AutoRouter's workspace permissions. Use Fusion or select a workspace without those settings.".into());
    }
    Ok(())
}

fn engine_command() -> Result<Command> {
    let mut command = Command::new(engine()?);
    apply_engine_env(&mut command);
    // User services inherit the manager's PATH. Reviewed hooks also use user-installed tools.
    let local_bin = home()?.join(".local/bin");
    let inherited = env::var_os("PATH");
    let mut paths: Vec<_> =
        env::split_paths(inherited.as_deref().unwrap_or("/usr/bin:/bin".as_ref()))
            .filter(|path| !path.as_os_str().is_empty())
            .collect();
    if !paths.contains(&local_bin) {
        paths.push(local_bin);
    }
    command.env("PATH", env::join_paths(paths)?);
    Ok(command)
}

fn controlled_config(command: &mut Command, prefs: &Preferences, code_host: bool) {
    permission_config(command);
    session_config(command, prefs, code_host);
}

/// Sandbox and approval policy. The engine refuses these from a client that resumes a session
/// over `--remote`; the server it connects to was started with them.
fn permission_config(command: &mut Command) {
    for setting in [
        "default_permissions=\"autorouter-workspace\"",
        "approval_policy=\"on-request\"",
        "approvals_reviewer=\"user\"",
    ] {
        command.args(["-c", setting]);
    }
    // The Linux sandbox re-execs this exact binary after entering Bubblewrap.
    let profile = format!(
        r#"permissions.{WORKSPACE_PROFILE}={{extends=":workspace",filesystem={{":root"="deny",":minimal"="read",":tmpdir"="deny",":slash_tmp"="deny",{}="read"}},network={{enabled=false}}}}"#,
        json!(command.get_program().to_string_lossy())
    );
    command.args(["-c", &profile]);
}

fn session_config(command: &mut Command, prefs: &Preferences, code_host: bool) {
    for setting in [
        "model_provider=\"openai\"",
        "chatgpt_base_url=\"https://chatgpt.com/backend-api/\"",
        "forced_login_method=\"chatgpt\"",
        "shell_environment_policy.inherit=\"core\"",
        "tui.status_line=[\"model-with-reasoning\",\"run-state\"]",
    ] {
        command.args(["-c", setting]);
    }
    // Auto passes nothing: the engine delegates only on request, and the user's config applies.
    let agents: &[&str] = match prefs.agents.as_deref() {
        Some("off") => &["agents.enabled=false"],
        Some("on") => &["agents.enabled=true", "agents.max_depth=1"],
        _ => &[],
    };
    for setting in agents {
        command.args(["-c", setting]);
    }
    let code = if code_host && prefs.code != Some(false) {
        "--enable"
    } else {
        "--disable"
    };
    command.args([code, "code_mode"]);
    // Lets the relay change model or effort between the sampling steps of one turn.
    command.args(["--enable", "step_model_switching"]);
}

fn has_code_host() -> Result<bool> {
    Ok(engine()?.with_file_name("codex-code-mode-host").is_file())
}

async fn connect(state: &State, fresh_process: bool) -> Result<Rpc> {
    if !fresh_process && let Some(path) = socket().filter(|path| path.exists()) {
        return Rpc::connect(&path).await;
    }
    let mut command = engine_command()?;
    command
        .current_dir(state.path())
        .args(["app-server", "--stdio"]);
    Rpc::spawn(command.into()).await
}

async fn workspace_probe(state: &State) -> Result<Value> {
    let executable = engine()?;
    let cwd = env::current_dir()?;
    let private = tempfile::NamedTempFile::new_in("/tmp")?;
    let endpoint = socket().filter(|path| path.exists());
    let mut rpc = match &endpoint {
        Some(path) => Rpc::connect(path).await?,
        None => {
            let mut command = engine_command()?;
            permission_config(&mut command);
            command
                .current_dir(state.path())
                .args(["app-server", "--stdio"]);
            Rpc::spawn(command.into()).await?
        }
    };
    let check = rpc
        .call(
            "command/exec",
            json!({
                "permissionProfile": WORKSPACE_PROFILE, "cwd": cwd, "timeoutMs": 5_000,
                "command": ["/bin/sh", "-c", "test -x \"$1\" && test ! -e \"$2\" && pwd -P",
                            "sh", executable, private.path()]
            }),
        )
        .await;
    rpc.close().await;
    let result = check?;
    if result["exitCode"].as_i64() != Some(0)
        || result["stdout"].as_str().map(str::trim_end) != cwd.to_str()
    {
        return Err(format!(
            "Workspace sandbox probe failed in {} ({})",
            cwd.display(),
            result
        )
        .into());
    }
    Ok(json!({"engine": executable, "cwd": cwd, "appServer": endpoint, "workspaceSandbox": "ok"}))
}

async fn doctor() -> Result<()> {
    let workspace = workspace_probe(&state()?).await;
    let mut report = fusion::ops::command("doctor", &[], client(), &version())
        .and_then(std::result::Result::ok)
        .ok_or("Could not read the Fusion health report")?;
    report["checks"]["velocity"] = match &workspace {
        Ok(probe) => probe.clone(),
        Err(error) => json!({"workspaceSandbox": "failed", "error": error.to_string()}),
    };
    print_json(&report)?;
    workspace.map(|_| ())
}

async fn catalog_details(state: &State) -> Result<Value> {
    let mut command = engine_command()?;
    command.current_dir(state.path()).args([
        "debug",
        "models",
        "-c",
        "forced_login_method=\"chatgpt\"",
    ]);
    let mut child = tokio::process::Command::from(command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    const LIMIT: u64 = 8 * 1024 * 1024;
    let mut output = Vec::new();
    tokio::time::timeout(Duration::from_secs(8), async {
        child
            .stdout
            .take()
            .ok_or("Missing Codex catalog output")?
            .take(LIMIT + 1)
            .read_to_end(&mut output)
            .await?;
        if output.len() as u64 > LIMIT || !child.wait().await?.success() {
            return Err("Codex catalog details were unavailable".into());
        }
        serde_json::from_slice(&output).map_err(|_| "Malformed Codex catalog details".into())
    })
    .await
    .map_err(|_| "Codex catalog details timed out")?
}

async fn live(state: &State, rpc: &mut Rpc, refresh: bool) -> Result<(Value, Catalog)> {
    let config = rpc
        .call("config/read", json!({"cwd": env::current_dir()?}))
        .await?;
    let config = config
        .get("config")
        .cloned()
        .ok_or("App Server did not return configuration")?;
    subscription_config(&config)?;
    let mut catalog = Catalog::discover(rpc, &config).await?;
    let cached = state.load::<Catalog>(CATALOG).ok().flatten();
    if let Some(cache) = cached.filter(|entry| {
        !refresh
            && entry.fresh()
            && entry.catalog_override == catalog.catalog_override
            && cache_matches_config(entry)
    }) {
        for model in &mut catalog.models {
            model.details = cache
                .models
                .iter()
                .find(|cached| cached.model == model.model)
                .and_then(|cached| cached.details.clone());
        }
    } else {
        if !catalog.catalog_override
            && let Ok(raw) = catalog_details(state).await
        {
            catalog.add_details(&raw)?;
        }
        state.save(CATALOG, &catalog)?;
    }
    Ok((config, catalog))
}

/// Start local service and terminal even when the window is spent, as long as nothing can be billed.
/// Returns the limits and, when spent, the message explaining the pause.
async fn require_unbillable(rpc: &mut Rpc) -> Result<(Value, Option<String>)> {
    let limits = rpc.call("account/rateLimits/read", json!({})).await?;
    if included_only(&limits) {
        return Ok((limits, None));
    }
    match registry::exhausted_for(&limits).filter(|_| registry::spend_free(&limits)) {
        Some(wait) => {
            let notice = exhausted_message(wait);
            Ok((limits, Some(notice)))
        }
        None => Err("Included ChatGPT usage is unverified, or can spill over into credits".into()),
    }
}

pub(crate) fn exhausted_message(wait: u64) -> String {
    format!(
        "Included ChatGPT usage is exhausted. It resets in {}h {:02}m. Saved sessions are unchanged; resume then.",
        wait / 3600,
        wait % 3600 / 60
    )
}

async fn require_included(rpc: &mut Rpc) -> Result<Value> {
    let limits = rpc.call("account/rateLimits/read", json!({})).await?;
    if !included_only(&limits) {
        return Err(match registry::exhausted_for(&limits) {
            Some(wait) => exhausted_message(wait),
            None => {
                "Included ChatGPT usage is exhausted, unverified, or can spill over into credits"
                    .into()
            }
        }
        .into());
    }
    Ok(limits)
}

fn print_json(data: &Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(data)?);
    Ok(())
}

fn show_catalog(catalog: &Catalog, cached: bool) -> Result<()> {
    print_json(&json!({
        "source": if cached { "cached" } else if catalog.catalog_override {
            "configured"
        } else { "app-server" },
        "interface": "Codex App Server model/list",
        "upstreamCachePossible": true,
        "provider": catalog.provider,
        "authenticationAtFetch": catalog.authentication,
        "fetchedAtUnixSeconds": catalog.fetched_at,
        "fresh": catalog.fresh(),
        "models": catalog.models
    }))
}

fn cache_matches_config(catalog: &Catalog) -> bool {
    use std::time::UNIX_EPOCH;

    let codex = env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| home().ok().map(|path| path.join(".codex")));
    codex.is_some_and(|codex| {
        ["auth.json", "config.toml"].into_iter().all(|name| {
            std::fs::metadata(codex.join(name))
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .is_none_or(|modified| modified.as_secs() <= catalog.fetched_at)
        })
    })
}

async fn models(args: &[String], state: &State) -> Result<()> {
    let force = match args {
        [] => false,
        [arg] if arg == "refresh" => true,
        _ => return Err("Usage: autorouter models [refresh]".into()),
    };
    let cached = state.load::<Catalog>(CATALOG).ok().flatten();
    if let Some(catalog) = cached
        .as_ref()
        .filter(|entry| !force && entry.fresh() && cache_matches_config(entry))
    {
        return show_catalog(catalog, true);
    }
    match async {
        let mut rpc = connect(state, force).await?;
        let (_, catalog) = live(state, &mut rpc, true).await?;
        show_catalog(&catalog, false)
    }
    .await
    {
        Ok(()) => Ok(()),
        Err(error) => {
            if let Some(catalog) = cached {
                show_catalog(&catalog, true)?;
            }
            Err(error)
        }
    }
}

async fn preferences(key: &str, args: &[String], state: &State) -> Result<()> {
    if args.len() > 1 {
        return Err("Expected one preference value".into());
    }
    let mut rpc = connect(state, false).await?;
    let (config, catalog) = live(state, &mut rpc, false).await?;
    let _lock = if args.is_empty() {
        None
    } else {
        Some(state.lock_preferences()?)
    };
    let mut prefs: Preferences = state.load(PREFS)?.unwrap_or_default();
    if let [value] = args {
        match key {
            "model" => prefs.model = Some(value.clone()),
            "effort" => prefs.effort = (value != "auto").then(|| value.clone()),
            "speed" => prefs.speed = Some(value.clone()),
            _ => unreachable!(),
        }
    }
    let automatic = auto(&prefs);
    let mut selected = prefs.clone();
    if automatic {
        let preview = routing::select(
            &catalog,
            &prefs,
            &routing::Demand::assess("", "", 0),
            None,
            &[],
            None,
        )?;
        selected.model = Some(preview.model);
        selected.effort = preview.effort;
    }
    let chosen = catalog.select(&selected, &config)?;
    if !args.is_empty() {
        state.save(PREFS, &prefs)?;
    }
    // Before a task exists, AUTO has not chosen a model or an effort.
    print_json(&json!({
        "mode": if automatic { "AUTO" } else { "MANUAL" },
        "model": if automatic { "auto" } else { &chosen.model.model },
        "source": if automatic { "automatic" } else { chosen.source },
        "effort": if automatic { prefs.effort.as_deref().or(Some("auto")) } else { chosen.effort },
        "supportedEfforts": chosen.model.supported_reasoning_efforts,
        "speed": chosen.speed,
        "serviceTiers": chosen.model.service_tiers,
        "details": chosen.model.details,
        "codeModeRequested": has_code_host()? && prefs.code != Some(false)
    }))
}

async fn launch(action: &str, args: &[String], state: &State) -> Result<()> {
    let mut prefs: Preferences = state.load(PREFS)?.unwrap_or_default();
    // Native startup overrides use validated preferences. Advanced Codex CLI flags
    // are available directly from its separately installed command.
    let mut passthrough = Vec::new();
    let mut options = Vec::new();
    let mut resume_thread = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--resume-thread" if action == "exec" => {
                resume_thread = Some(
                    rest.next()
                        .filter(|id| session_id(id))
                        .ok_or("Invalid session identifier")?
                        .clone(),
                )
            }
            "--" => {
                passthrough.extend(rest.cloned());
                break;
            }
            "-m" | "--model" => {
                prefs.model = Some(rest.next().ok_or("Missing model identifier")?.clone())
            }
            "--no-alt-screen" if action != "exec" => options.push(arg.clone()),
            "--json" | "--ephemeral" if action == "exec" => options.push(arg.clone()),
            "--last" | "--all" if action == "resume" => options.push(arg.clone()),
            _ if arg.starts_with("--model=") => prefs.model = Some(arg[8..].to_owned()),
            _ if arg.starts_with('-') => {
                return Err(
                    "Use AutoRouter preferences for model settings. Start literal prompts with --."
                        .into(),
                );
            }
            _ => passthrough.push(arg.clone()),
        }
    }
    if action == "attach" && (passthrough.len() != 1 || !session_id(&passthrough[0])) {
        return Err("Usage: autorouter attach SESSION".into());
    }
    let endpoint = socket().filter(|path| path.exists());
    if action == "attach" && endpoint.is_none() {
        return Err("Start the local App Server with autorouter persist on".into());
    }

    let mut rpc = connect(state, false).await?;
    let (config, catalog) = live(state, &mut rpc, false).await?;
    // One-shot work fails outright at a spent window. An interactive session can still be read.
    let (limits, paused) = if matches!(action, "native" | "attach" | "resume") {
        require_unbillable(&mut rpc).await?
    } else {
        (require_included(&mut rpc).await?, None)
    };
    if let Some(notice) = &paused {
        eprintln!("AutoRouter: {notice}");
    }
    let allowance = routing::remaining(&limits);
    let automatic = auto(&prefs);
    let mut selected = prefs.clone();
    let mut decision = None;
    if automatic {
        let history: Vec<routing::Receipt> = state.load(routing::HISTORY)?.unwrap_or_default();
        let objective = if matches!(action, "attach" | "resume") {
            String::new()
        } else {
            passthrough.join(" ")
        };
        let demand = routing::Demand::assess(&objective, "", 0);
        let receipt = routing::select(&catalog, &prefs, &demand, allowance, &history, None)?;
        selected.model = Some(receipt.model.clone());
        selected.effort = receipt.effort.clone();
        decision = Some(receipt);
    }
    let chosen = catalog.select(&selected, &config)?;
    let mut command = engine_command()?;
    let code_host = has_code_host()?;
    require_model_tool_mode(chosen.model, &prefs, code_host)?;
    // Every terminal on the background server goes through the relay, which gives the session this
    // folder and the AutoRouter permissions. The relay routes models only in AUTO mode.
    let routed_terminal =
        (automatic || endpoint.is_some()) && matches!(action, "native" | "attach" | "resume");
    if matches!(action, "attach" | "resume") && (routed_terminal || endpoint.is_some()) {
        session_config(&mut command, &prefs, code_host);
    } else {
        controlled_config(&mut command, &prefs, code_host);
    }
    if !routed_terminal && action != "exec" {
        if let Some(endpoint) = endpoint.as_ref() {
            command.args(["--remote", &format!("unix://{}", endpoint.display())]);
        } else {
            command.arg("--no-daemon");
        }
    } else if !routed_terminal {
        command.arg("--no-daemon");
    }
    // A resumed session keeps its model and effort unless the operator pins an override.
    if !matches!(action, "attach" | "resume") || prefs.model.as_deref().is_some_and(|m| m != "auto")
    {
        command.args(["--model", &chosen.model.model]);
        if let Some(effort) = chosen.effort {
            command.args(["-c", &format!("model_reasoning_effort={}", json!(effort))]);
        }
    }
    if !matches!(action, "attach" | "resume")
        && let Some(setting) = context::launch_override(&config)
    {
        command.args(["-c", &setting]);
    }
    let tier = if chosen.speed == "standard" {
        "default"
    } else {
        chosen.speed
    };
    command.args(["-c", &format!("service_tier={}", json!(tier))]);
    let mut command_args = Vec::new();
    match action {
        "attach" | "resume" => command_args.push("resume".into()),
        "exec" | "agents" => command_args.push(action.into()),
        _ => (),
    }
    if let Some(thread) = resume_thread {
        command_args.extend(["resume".into(), thread]);
    }
    command_args.extend(options);
    if !passthrough.is_empty() {
        command_args.push("--".into());
        command_args.extend(passthrough);
    }
    rpc.close().await;
    if routed_terminal {
        return relay::launch(
            command,
            state,
            &catalog,
            &prefs,
            &limits,
            endpoint.as_deref(),
            &command_args,
        )
        .await;
    }
    if let Some(decision) = decision {
        routing::record(state, decision)?;
    }
    Err(command.args(command_args).exec().into())
}

fn auto(prefs: &Preferences) -> bool {
    matches!(prefs.model.as_deref(), None | Some("auto"))
}

async fn route_command(args: &[String], state: &State) -> Result<()> {
    let prefs: Preferences = state.load(PREFS)?.unwrap_or_default();
    let history: Vec<routing::Receipt> = state.load(routing::HISTORY)?.unwrap_or_default();
    match args {
        [] => print_json(
            &json!({"mode":if auto(&prefs) {"AUTO"} else {"MANUAL"}, "reservePercent":prefs.reserve.unwrap_or(routing::DEFAULT_RESERVE), "lastDecision":history.last()}),
        ),
        [command] if command == "history" => print_json(&json!(history)),
        [command] if command == "explain" => print_json(&json!(history.last())),
        [command, rest @ ..] if command == "explain" => {
            let mut rpc = connect(state, false).await?;
            let (_, catalog) = live(state, &mut rpc, false).await?;
            // Explaining a route costs no inference, so it also works at an exhausted window.
            let limits = rpc.call("account/rateLimits/read", json!({})).await?;
            let allowance = routing::remaining(&limits);
            let demand = routing::Demand::assess(&rest.join(" "), "", 0);
            print_json(&json!(routing::select(
                &catalog, &prefs, &demand, allowance, &history, None
            )?))
        }
        [command, value] if command == "reserve" => {
            let reserve: u8 = value.parse()?;
            if reserve > 50 {
                return Err("The reserve must be between 0 and 50 percent".into());
            }
            let _lock = state.lock_preferences()?;
            let mut prefs: Preferences = state.load(PREFS)?.unwrap_or_default();
            prefs.reserve = Some(reserve);
            state.save(PREFS, &prefs)
        }
        _ => Err("Usage: autorouter route [history|explain [TASK]|reserve PERCENT]".into()),
    }
}

fn route_phase() -> Result<()> {
    use std::io::Read;
    let mut input = Vec::new();
    std::io::stdin().take(524_289).read_to_end(&mut input)?;
    if input.len() > 524_288 {
        return Err("Routing input exceeds the limit".into());
    }
    let input: Value = serde_json::from_slice(&input)?;
    let catalog: Catalog = serde_json::from_value(input["catalog"].clone())?;
    let prefs: Preferences = serde_json::from_value(input["preferences"].clone())?;
    let demand = routing::Demand::assess(
        input["objective"].as_str().unwrap_or(""),
        input["phase"].as_str().unwrap_or(""),
        input["failures"].as_u64().unwrap_or(0).min(255) as u8,
    );
    print_json(&json!(routing::select(
        &catalog,
        &prefs,
        &demand,
        input["remaining"].as_f64(),
        &[],
        None
    )?))
}

fn systemctl(args: &[&str]) -> Result<()> {
    let exit = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .status()?;
    if !exit.success() {
        return Err(format!("systemctl {} failed ({exit})", args[0]).into());
    }
    Ok(())
}

async fn daemon(args: &[String]) -> Result<()> {
    match args {
        [] => systemctl(&["status", UNIT, "--no-pager", "--lines=0"]),
        [action] if action == "on" => {
            let path = socket().ok_or("XDG_RUNTIME_DIR is unavailable")?;
            systemctl(&["start", UNIT])?;
            tokio::time::timeout(std::time::Duration::from_secs(18), async {
                while !path.exists() {
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
                Rpc::connect(&path).await?;
                Ok::<(), Box<dyn std::error::Error>>(())
            })
            .await
            .map_err(
                |_| "The user service did not open a private socket. Check autorouter persist.",
            )??;
            println!("AutoRouter App Server is ready.");
            Ok(())
        }
        [action] if action == "off" => systemctl(&["stop", UNIT]),
        [action] if action == "enable" => systemctl(&["enable", UNIT]),
        [action] if action == "disable" => systemctl(&["disable", UNIT]),
        _ => Err("Usage: autorouter persist [on|off] or autorouter daemon [enable|disable]".into()),
    }
}

fn auth(action: &str, args: &[String]) -> Result<()> {
    if !args.is_empty() && (action != "login" || args != ["status"]) {
        return Err("Use autorouter login [status] or autorouter logout".into());
    }
    if args.is_empty() && socket().is_some_and(|path| path.exists()) {
        return Err("Stop the local App Server before changing authentication".into());
    }
    let status = engine_command()?.arg(action).args(args).status()?;
    if !status.success() {
        return Err(format!("Codex {action} exited with {status}").into());
    }
    if args.is_empty() {
        match std::fs::remove_file(state()?.path().join(CATALOG)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => (),
        }
    }
    Ok(())
}

async fn server() -> Result<()> {
    let state = state()?;
    let endpoint = socket().ok_or("XDG_RUNTIME_DIR is unavailable")?;
    let prefs: Preferences = state.load(PREFS)?.unwrap_or_default();
    let mut probe = connect(&state, true).await?;
    let (config, catalog) = live(&state, &mut probe, false).await?;
    // The service stays up through an exhausted window; each launch and turn is gated separately.
    if let (_, Some(notice)) = require_unbillable(&mut probe).await? {
        eprintln!("AutoRouter: {notice}");
    }
    let mut selected = prefs.clone();
    if auto(&prefs) {
        let preview = routing::select(
            &catalog,
            &prefs,
            &routing::Demand::assess("", "", 0),
            None,
            &[],
            None,
        )?;
        selected.model = Some(preview.model);
        selected.effort = preview.effort;
    }
    let chosen = catalog.select(&selected, &config)?;
    probe.close().await;

    let mut command = engine_command()?;
    command.current_dir(state.path());
    let code_host = has_code_host()?;
    require_model_tool_mode(chosen.model, &prefs, code_host)?;
    controlled_config(&mut command, &prefs, code_host);
    command.args(["-c", &format!("model={}", json!(chosen.model.model))]);
    if let Some(effort) = chosen.effort {
        command.args(["-c", &format!("model_reasoning_effort={}", json!(effort))]);
    }
    command.args([
        "app-server",
        "--listen",
        &format!("unix://{}", endpoint.display()),
    ]);
    Err(command.exec().into())
}

fn require_model_tool_mode(
    model: &registry::Model,
    prefs: &Preferences,
    code_host: bool,
) -> Result<()> {
    if (!code_host || prefs.code == Some(false))
        && model.details.as_ref().and_then(|d| d.tool_mode.as_deref()) == Some("code_mode_only")
    {
        return Err(
            "This model requires Code Mode. Enable it or explicitly choose a compatible model."
                .into(),
        );
    }
    Ok(())
}

async fn service_rpc() -> Result<Rpc> {
    let endpoint = socket()
        .filter(|path| path.exists())
        .ok_or("Start the local App Server with autorouter persist on")?;
    Rpc::connect(&endpoint).await
}

fn session_id(id: &str) -> bool {
    id.len() <= 80
        && !id.is_empty()
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

async fn recent_turn(rpc: &mut Rpc, id: &str) -> Result<Value> {
    let response = rpc
        .call("thread/turns/list", json!({"threadId": id, "limit": 1}))
        .await?;
    Ok(response["data"][0].clone())
}

async fn jobs(args: &[String]) -> Result<()> {
    if !args.is_empty() {
        return Err("Usage: autorouter jobs".into());
    }
    let mut rpc = service_rpc().await?;
    let list = rpc.call("thread/loaded/list", json!({})).await?;
    let sessions: Vec<String> =
        serde_json::from_value(list["data"].clone()).map_err(|_| "Invalid loaded session list")?;
    print_json(&json!({"loadedSessions": sessions, "more": list["nextCursor"].is_string()}))
}

async fn pause_or_stop(action: &str, args: &[String]) -> Result<()> {
    let [id] = args else {
        return Err("A session identifier is required".into());
    };
    if !session_id(id) {
        return Err("Invalid session identifier".into());
    }
    let mut rpc = service_rpc().await?;
    let goal = rpc.call("thread/goal/get", json!({"threadId": id})).await?;
    if goal["goal"]["status"] == "active" {
        rpc.call(
            "thread/goal/set",
            json!({"threadId": id, "status": "paused", "origin": "user"}),
        )
        .await?;
    }
    let turn = recent_turn(&mut rpc, id).await?;
    let mut requested = false;
    if let Some(turn_id) = turn["id"]
        .as_str()
        .filter(|_| turn["status"] == "inProgress")
    {
        rpc.call("turn/interrupt", json!({"threadId": id, "turnId": turn_id}))
            .await?;
        requested = true;
    }
    if action == "stop" {
        rpc.call("thread/backgroundTerminals/clean", json!({"threadId": id}))
            .await?;
        tokio::time::timeout(std::time::Duration::from_secs(8), async {
            loop {
                let active = recent_turn(&mut rpc, id).await?["status"] == "inProgress";
                let jobs = rpc
                    .call(
                        "thread/backgroundTerminals/list",
                        json!({"threadId": id, "limit": 1}),
                    )
                    .await?;
                let jobs = jobs["data"]
                    .as_array()
                    .ok_or("Malformed background terminal list")?;
                if !active && jobs.is_empty() {
                    return Ok::<(), Box<dyn std::error::Error>>(());
                }
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            }
        })
        .await
        .map_err(|_| "Could not verify session interruption and background terminal cleanup")??;
    }
    print_json(
        &json!({"session": id, "action": action, "interruptRequested": requested,
                       "backgroundTerminalsCleared": action == "stop"}),
    )
}

fn delegation(args: &[String], state: &State) -> Result<()> {
    let mut prefs: Preferences = state.load(PREFS)?.unwrap_or_default();
    match args {
        [] => (),
        [mode] if matches!(mode.as_str(), "off" | "auto" | "on") => {
            if socket().is_some_and(|path| path.exists()) {
                return Err(
                    "Stop the local App Server before changing the sub-agent policy".into(),
                );
            }
            let _lock = state.lock_preferences()?;
            prefs = state.load(PREFS)?.unwrap_or_default();
            prefs.agents = (mode != "auto").then(|| mode.clone());
            state.save(PREFS, &prefs)?;
        }
        _ => return Err("Usage: autorouter delegation [off|auto|on]".into()),
    }
    print_json(
        &json!({"delegation": prefs.agents.as_deref().unwrap_or("auto"),
        "maxDepth": "engine default; 1 when on"}),
    )
}

async fn code(args: &[String], state: &State) -> Result<()> {
    let mut prefs: Preferences = state.load(PREFS)?.unwrap_or_default();
    match args {
        [] => (),
        [mode] if matches!(mode.as_str(), "on" | "off") => {
            if socket().is_some_and(|path| path.exists()) {
                return Err(
                    "Stop the local App Server before changing its Code Mode setting".into(),
                );
            }
            let _lock = state.lock_preferences()?;
            prefs = state.load(PREFS)?.unwrap_or_default();
            prefs.code = Some(mode == "on");
            state.save(PREFS, &prefs)?;
        }
        [mode, id] if mode == "inspect" && session_id(id) => {
            let mut rpc = service_rpc().await?;
            let data = rpc
                .call(
                    "thread/turns/list",
                    json!({"threadId": id, "limit": 1, "itemsView": "full"}),
                )
                .await?;
            let turn = &data["data"][0];
            let items: Vec<_> = turn["items"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|item| {
                    json!({"type":item["type"], "id":item["id"], "status":item["status"],
                    "exitCode":item["exitCode"]})
                })
                .collect();
            return print_json(&json!({"session":id, "lastTurn": turn["id"], "items": items}));
        }
        _ => return Err("Usage: autorouter code [on|off|inspect SESSION]".into()),
    }
    print_json(
        &json!({"requested": prefs.code != Some(false), "hostInstalled": has_code_host()?,
        "execution": "Codex tool broker", "fallback": "only for models that allow conventional tools"}),
    )
}

fn legacy(action: &str, args: &[String]) -> Result<()> {
    let release = env::var_os("AUTOROUTER_RELEASE")
        .map(PathBuf::from)
        .ok_or("Fusion requires an installed AutoRouter release")?;
    let mut command = Command::new("python3");
    let path = release.join("src");
    let paths = env::var_os("PYTHONPATH")
        .map(|value| env::split_paths(&value).collect::<Vec<_>>())
        .unwrap_or_default();
    command
        .env(
            "PYTHONPATH",
            env::join_paths(std::iter::once(path).chain(paths))?,
        )
        .args([
            "-m",
            if action == "mcp" {
                "autorouter.mcp"
            } else if action == "admin" {
                "autorouter.cli"
            } else {
                "autorouter.native"
            },
        ]);
    match action {
        "mcp" => (),
        "admin" => {
            command.args(args);
        }
        "fusion" => {
            command.arg("tui");
        }
        _ => {
            command.arg(action).args(args);
        }
    }
    if let Ok(engine) = engine() {
        command.env("AUTOROUTER_OFFICIAL_CODEX", engine);
    }
    command.env("AUTOROUTER_ROUTE_BINARY", env::current_exe()?);
    Err(command.exec().into())
}

/// The Codex executable the native paths drive: the pinned package, else the operator's own.
fn client() -> Option<String> {
    engine()
        .ok()
        .or_else(|| env::var_os("AUTOROUTER_OFFICIAL_CODEX").map(PathBuf::from))
        .or_else(|| {
            env::split_paths(&env::var_os("PATH")?)
                .map(|directory| directory.join("codex"))
                .find(|path| path.is_file())
        })
        .map(|path| path.canonicalize().unwrap_or(path).display().to_string())
}

/// The terminal frontend over the native service; the compatibility interface if it is not built.
fn interface(args: &[String]) -> Result<()> {
    let executable = env::current_exe()?;
    let found = [
        env::var_os("AUTOROUTER_TUI").map(PathBuf::from),
        env::var_os("AUTOROUTER_RELEASE").map(|r| PathBuf::from(r).join("bin/autorouter-tui")),
        executable.parent().map(|d| d.join("autorouter-tui")),
    ]
    .into_iter()
    .flatten()
    .find(|path| path.is_file());
    let native = env::var_os("AUTOROUTER_NATIVE_FUSION").is_none_or(|v| v != "0");
    let Some(frontend) = found.filter(|_| native) else {
        return legacy("fusion", args);
    };
    let mut command = Command::new(frontend);
    if env::var_os("AUTOROUTER_BACKEND").is_none() {
        command.env(
            "AUTOROUTER_BACKEND",
            format!("{} fusion-service", executable.display()),
        );
    }
    Err(command.args(args).exec().into())
}

/// `run`, admitted and executed here unless the path is not ported yet.
fn admission(args: &[String]) -> Result<()> {
    if env::var_os("AUTOROUTER_NATIVE_FUSION").is_some_and(|v| v == "0") {
        return legacy("run", args);
    }
    let codex = client();
    let trace = |backend: &str| {
        if env::var_os("AUTOROUTER_TRACE_ADMISSION").is_some() {
            eprintln!("AutoRouter admission: {backend}");
        }
    };
    match fusion::admit::command(args, &fusion::admit::Environment { codex }) {
        fusion::admit::Outcome::Done(code) => {
            trace("native");
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        fusion::admit::Outcome::Fallback(reason) => {
            trace(&format!("compatibility backend ({reason})"));
            legacy("run", args)
        }
    }
}

struct Local {
    state: PathBuf,
    config: Value,
    vault: PathBuf,
    projects: Vec<(&'static str, PathBuf, PathBuf)>,
}

/// The shared memory and graph locations, as `cli.paths()` resolves them.
fn local() -> Result<Local> {
    let home = home()?;
    let state = env::var_os("AUTOROUTER_HOME")
        .map_or_else(|| home.join(".local/state/autorouter"), PathBuf::from);
    let path = env::var_os("AUTOROUTER_CONFIG").map_or_else(
        || home.join(".config/autorouter/config.json"),
        PathBuf::from,
    );
    let config: Value = match std::fs::read(&path) {
        Ok(data) => serde_json::from_slice(&data)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(error) => return Err(error.into()),
    };
    let vault = config["vault"]
        .as_str()
        .map_or_else(|| home.join("Documents/AutoRouter-Brain"), PathBuf::from);
    let release = env::var_os("AUTOROUTER_RELEASE")
        .map(PathBuf::from)
        .map_or_else(env::current_dir, Ok)?;
    rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
    std::fs::create_dir_all(&state)?;
    let projects = graph::projects(&state, &config, &release, &home);
    Ok(Local {
        state,
        config,
        vault,
        projects,
    })
}

/// Embedding retrieval stays in Python when it is explicitly enabled.
fn embeddings(local: &Local) -> bool {
    local.config["embeddings"]["enabled"] == true
}

fn memory_mcp() -> Result<()> {
    let local = local()?;
    if embeddings(&local) {
        return legacy("mcp", &[]);
    }
    mcp::Server::new(local.state, local.projects, &local.vault)?.serve()
}

fn memory_watch(args: &[String]) -> Result<()> {
    let local = local()?;
    if embeddings(&local) {
        return legacy("memory", args);
    }
    watch::run(memory::Memory::open(
        &local.vault,
        &local.state.join("memory.sqlite"),
    )?)
}

fn native_fusion() -> bool {
    env::var_os("AUTOROUTER_NATIVE_FUSION").is_none_or(|v| v != "0")
}

fn version() -> String {
    env!("CARGO_PKG_VERSION").replace("-rc.", "rc")
}

/// Operator administration served natively; anything else stays with the compatibility code.
fn operator(action: &str, args: &[String]) -> Result<()> {
    let outcome = if native_fusion() {
        fusion::ops::command(action, args, client(), &version())
    } else {
        None
    };
    match outcome {
        None => legacy(action, args),
        // The command has already written its own text.
        Some(Ok(Value::Null)) => Ok(()),
        Some(Ok(value)) => print_json(&value),
        Some(Err(error)) => {
            eprintln!("AutoRouter Fusion: {error}");
            std::process::exit(1);
        }
    }
}

/// `autorouter-admin`: the memory index is native; the legacy engine's commands are not.
fn admin(args: &[String]) -> Result<()> {
    match args.split_first() {
        Some((first, rest)) if first == "memory" && rest == ["watch"] => memory_watch(args),
        Some((first, rest)) if first == "memory" && native_fusion() => {
            match fusion::ops::command("memory", rest, client(), &version()) {
                Some(Ok(Value::Null)) => Ok(()),
                Some(Ok(value)) => print_json(&value),
                Some(Err(error)) => Err(error.to_string().into()),
                None => legacy("admin", args),
            }
        }
        _ => legacy("admin", args),
    }
}

/// `graph status|refresh|query [QUERY]` and `knowledge search QUERY`.
fn knowledge(action: &str, args: &[String]) -> Result<()> {
    let usage = "Usage: autorouter graph status|refresh|query TOPIC [--project autorouter|native] [--force], or autorouter knowledge search TOPIC [--state STATE], or autorouter knowledge record";
    if action == "knowledge" && args.first().is_some_and(|a| a == "record") {
        return print_json(&autorouter_runtime::fusion::knowledge::record(&args[1..])?);
    }
    let (mut project, mut force, mut words) = (None, false, Vec::new());
    let mut state = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--project" => project = Some(rest.next().ok_or(usage)?.as_str()),
            "--force" => force = true,
            "--state" if action == "knowledge" => {
                let wanted = rest.next().ok_or(usage)?.as_str();
                if !autorouter_runtime::fusion::knowledge::STATES.contains(&wanted) {
                    return Err(
                        "--state is verified, historical, revalidation-required or superseded"
                            .into(),
                    );
                }
                state = Some(wanted);
            }
            _ if arg.starts_with('-') => return Err(usage.into()),
            _ => words.push(arg.as_str()),
        }
    }
    let local = local()?;
    let chosen: Vec<_> = local
        .projects
        .iter()
        .filter(|(name, ..)| project.is_none_or(|wanted| wanted == *name))
        .collect();
    if chosen.is_empty() {
        return Err("No sources are available for that graph project".into());
    }
    match (action, words.as_slice()) {
        ("graph", ["refresh"]) => {
            for (name, root, directory) in chosen {
                graph::refresh(root, directory, force)
                    .map_err(|error| format!("{name} graph: {error}"))?;
            }
            Ok(())
        }
        ("graph", ["status"]) => print_json(&Value::Object(
            chosen
                .into_iter()
                .map(|(name, root, directory)| (name.to_string(), graph::status(root, directory)))
                .collect(),
        )),
        ("graph", ["query", topic]) => {
            let (_, root, directory) = chosen[0];
            let topic: String = topic.chars().take(240).collect();
            print_json(&graph::query(root, directory, &topic))
        }
        ("knowledge", ["search", topic]) if !embeddings(&local) => {
            let mut server =
                mcp::Server::new(local.state.clone(), local.projects.clone(), &local.vault)?;
            let mut found = server.knowledge(&json!({
                "query": topic, "project": project.unwrap_or("autorouter")}))?;
            if autorouter_runtime::context::enabled() {
                autorouter_runtime::fusion::knowledge::search(
                    topic,
                    state,
                    &local.vault,
                    &mut found,
                )?;
            }
            print_json(&found)
        }
        ("knowledge", _) if embeddings(&local) => {
            let forwarded: Vec<String> = args.to_vec();
            legacy("knowledge", &forwarded)
        }
        _ => Err(usage.into()),
    }
}

async fn run() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let raw = args.first().map_or("", String::as_str);
    let action = raw
        .strip_prefix('/')
        .filter(|_| !raw[1..].contains('/'))
        .unwrap_or(raw);
    let tail = args.get(1..).unwrap_or_default();
    match action {
        "version" | "--version" | "-V" => println!("AutoRouter {}", env!("CARGO_PKG_VERSION")),
        "help" | "--help" | "-h" => print!("{HELP}"),
        "runtime-server" => server().await?,
        "memory-mcp" if tail.is_empty() => memory_mcp()?,
        "memory" if tail == ["watch"] => memory_watch(tail)?,
        "graph" | "knowledge" => knowledge(action, tail)?,
        "job" => jobs::command(tail, &state()?).await?,
        "route-phase" if tail.is_empty() => route_phase()?,
        "persist" | "daemon" => daemon(tail).await?,
        "login" | "logout" => auth(action, tail)?,
        "detach" => println!("Close the attached terminal. The local App Server stays up."),
        "jobs" => jobs(tail).await?,
        "pause" | "stop" => pause_or_stop(action, tail).await?,
        "models" if tail.is_empty() || tail == ["refresh"] => models(tail, &state()?).await?,
        "models" if tail == ["status"] => models(&[], &state()?).await?,
        "model" | "effort" | "speed" if !tail.iter().any(|arg| arg.starts_with("--")) => {
            preferences(action, tail, &state()?).await?
        }
        "code" => code(tail, &state()?).await?,
        "delegation" => delegation(tail, &state()?)?,
        "auto" if tail.is_empty() => preferences("model", &["auto".into()], &state()?).await?,
        "route" => route_command(tail, &state()?).await?,
        "usage" if tail.is_empty() => {
            let state = state()?;
            let mut rpc = connect(&state, false).await?;
            let account = rpc
                .call("account/read", json!({"refreshToken": false}))
                .await?;
            if account["account"]["type"] != "chatgpt" {
                return Err("ChatGPT login is required".into());
            }
            print_json(&usage_view(
                &rpc.call("account/rateLimits/read", json!({})).await?,
            ))?;
        }
        "attach" | "resume" | "exec" | "agents" | "native" => {
            launch(action, tail, &state()?).await?
        }
        "status" | "fusion-history" if fusion::handles(action, tail) => {
            match fusion::run(action, tail) {
                Ok(value) => print_json(&value)?,
                Err(error) => {
                    eprintln!("AutoRouter Fusion: {error}");
                    std::process::exit(1);
                }
            }
        }
        "fusion" | "tui" => interface(tail)?,
        "fusion-mcp"
            if tail.is_empty()
                && env::var_os("AUTOROUTER_NATIVE_FUSION").is_none_or(|v| v != "0") =>
        {
            fusion::run::mcp::serve(&env!("CARGO_PKG_VERSION").replace("-rc.", "rc"))
        }
        "handoff" if env::var_os("AUTOROUTER_NATIVE_FUSION").is_none_or(|v| v != "0") => {
            match fusion::run::mcp::handoff(tail, &env!("CARGO_PKG_VERSION").replace("-rc.", "rc"))
            {
                Ok((value, None)) => print_json(&value)?,
                Ok((_, Some(task))) => admission(&["--resume".into(), task, "--quiet".into()])?,
                Err(error) => {
                    eprintln!("AutoRouter Fusion: {error}");
                    std::process::exit(1);
                }
            }
        }
        "control" | "publication" | "fusion-workspace" | "connect" | "disconnect"
            if env::var_os("AUTOROUTER_NATIVE_FUSION").is_none_or(|v| v != "0") =>
        {
            match fusion::service::admin(action, tail) {
                Some(Ok(value)) => print_json(&value)?,
                Some(Err(error)) => {
                    eprintln!("AutoRouter Fusion: {error}");
                    std::process::exit(1);
                }
                None => operator(action, tail)?,
            }
        }
        "fusion-service" if tail.is_empty() => fusion::service::serve(client()),
        "local-watch" if tail.len() == 1 => fusion::local::watch(tail[0].parse()?)?,
        "run" => admission(tail)?,
        "--mode" | "--provider" | "--collaborate" | "--resume" | "--plan-only" => admission(&args)?,
        "admin" => admin(tail)?,
        "context" => {
            if let Some(value) = context::command(tail)? {
                print_json(&value)?;
            }
        }
        "hosts" | "install" | "uninstall" | "workspace" | "serve" | "session-context"
            if native_fusion() =>
        {
            if let Some(value) = fusion::hosts::command(action, tail, &version())? {
                print_json(&value)?;
            }
        }
        "update" if native_fusion() && (tail == ["check"] || tail == ["automatic"]) => {
            maintenance::update(tail == ["automatic"])?
        }
        "models" if native_fusion() && tail == ["evaluate"] => maintenance::evaluate().await?,
        "models" if native_fusion() && tail.len() == 2 && tail[0] == "benchmark" => {
            maintenance::benchmark(&tail[1]).await?
        }
        "doctor" if tail.is_empty() && native_fusion() => doctor().await?,
        // `doctor --native` and `memory doctor` inspect the legacy engine's plugins and hooks.
        "providers" | "status" | "doctor" | "remember" | "toolchain" | "claude" | "local"
        | "speed" | "routing" | "code-mode" | "update" | "artifacts" | "capabilities"
        | "security" => operator(action, tail)?,
        "classic" | "fusion-mcp" | "connect" | "disconnect" | "handoff" | "control"
        | "fusion-history" | "fusion-workspace" | "publication" | "install" | "uninstall"
        | "hosts" | "workspace" | "serve" | "session-context" | "models" | "learning"
        | "memory" => legacy(action, tail)?,
        _ => launch("native", &args, &state()?).await?,
    }
    Ok(())
}

fn main() {
    // The provider helper is synchronous and owns its own blocking HTTP runtime.
    if std::env::args().nth(1).as_deref() == Some("provider") {
        autorouter_providers::serve::serve();
        return;
    }
    let fusion_command = std::env::args().nth(1);
    if matches!(
        fusion_command.as_deref(),
        Some("fusion-execute" | "fusion-tools")
    ) {
        let outcome = if fusion_command.as_deref() == Some("fusion-tools") {
            fusion::tools()
        } else {
            fusion::execute()
        };
        match outcome {
            Ok(outcome) => println!("{outcome}"),
            Err(error) => {
                eprintln!("AutoRouter Fusion: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    let outcome = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(Into::into)
        .and_then(|runtime| runtime.block_on(run()));
    if let Err(error) = outcome {
        eprintln!("AutoRouter: {error}");
        std::process::exit(1);
    }
}
