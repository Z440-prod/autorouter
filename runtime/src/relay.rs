//! Route at App Server turn boundaries while keeping approvals and tool events on the native connection.
use crate::registry::{Catalog, Preferences, State, identifier};
use crate::routing::{self, Demand, Receipt};
use crate::rpc::{FRAME, Result, Rpc};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use tokio::net::UnixListener;
use tokio::time::timeout;
use tokio_tungstenite::{
    accept_async_with_config,
    tungstenite::protocol::{Message, WebSocketConfig},
};

#[derive(Default)]
struct Thread {
    previous: Option<Receipt>,
    pending: Option<Pending>,
    failures: u8,
    manual: bool,
}

struct Pending {
    request: Value,
    turn_id: Option<String>,
    receipt: Receipt,
    started: Instant,
    tool_failures: u8,
}

pub(crate) async fn launch(
    mut command: Command,
    state: &State,
    catalog: &Catalog,
    prefs: &Preferences,
    allowance: Option<f64>,
    socket: Option<&Path>,
    args: &[String],
) -> Result<()> {
    let mut upstream = if let Some(path) = socket {
        Rpc::connect_raw(path).await?
    } else {
        let mut server = crate::engine_command()?;
        crate::controlled_config(&mut server, prefs, crate::has_code_host()?);
        server.args(["app-server", "--stdio"]);
        Rpc::spawn_raw(server.into()).await?
    };
    let dir = tempfile::Builder::new()
        .prefix("velocity-")
        .tempdir_in("/tmp")?;
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))?;
    let path = dir.path().join("app.sock");
    let listener = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    command
        .args(["--remote", &format!("unix://{}", path.display())])
        .args(args);
    let mut client = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()?;
    let stream = tokio::select! {
        result = timeout(Duration::from_secs(12), listener.accept()) => result??.0,
        status = client.wait() => return client_result(status?),
    };
    if stream.peer_cred()?.uid() != rustix::process::geteuid().as_raw() {
        return Err("The terminal relay accepts only this user's client".into());
    }
    let config = WebSocketConfig::default()
        .max_message_size(Some(FRAME))
        .max_frame_size(Some(FRAME));
    let mut downstream = timeout(
        Duration::from_secs(12),
        accept_async_with_config(stream, Some(config)),
    )
    .await??;
    let mut threads: HashMap<String, Thread> = HashMap::new();
    let mut decisions: Vec<Receipt> = state.load(routing::HISTORY)?.unwrap_or_default();
    let mut allowance = allowance;
    loop {
        tokio::select! {
            status = client.wait() => return client_result(status?),
            inbound = downstream.next() => {
                match inbound.transpose()? {
                    Some(Message::Text(text)) => {
                        let mut message: Value = serde_json::from_str(&text)?;
                        if let Err(error) = route_turn(&mut message, catalog, prefs, allowance, &decisions, &mut threads) {
                            downstream.send(Message::Text(json!({"id":message["id"],"error":{"code":-32602,"message":error.to_string()}}).to_string().into())).await?;
                            continue;
                        }
                        upstream.send(message).await?;
                    }
                    Some(Message::Ping(_)) => downstream.flush().await?,
                    Some(Message::Close(_)) | None => break,
                    Some(Message::Pong(_)) => (),
                    _ => return Err("Unexpected terminal relay frame".into()),
                }
            }
            outgoing = upstream.receive() => {
                let message = outgoing?;
                observe(&message, &mut threads, &mut allowance, state, &mut decisions)?;
                downstream.send(Message::Text(message.to_string().into())).await?;
            }
        }
    }
    client_result(client.wait().await?)
}

fn client_result(status: std::process::ExitStatus) -> Result<()> {
    if status.success() {
        Ok(())
    } else {
        Err(format!("Native terminal exited with {status}").into())
    }
}

fn route_turn(
    message: &mut Value,
    catalog: &Catalog,
    prefs: &Preferences,
    allowance: Option<f64>,
    history: &[Receipt],
    threads: &mut HashMap<String, Thread>,
) -> Result<()> {
    let method = message["method"].as_str().unwrap_or_default();
    if !matches!(method, "turn/start" | "thread/settings/update") {
        return Ok(());
    }
    let Some(id) = message["params"]["threadId"]
        .as_str()
        .filter(|id| crate::session_id(id))
    else {
        return Ok(());
    };
    if threads.len() >= 128 && !threads.contains_key(id) {
        return Err("Too many routed threads in this terminal".into());
    }
    let thread = threads.entry(id.to_owned()).or_default();
    if method == "thread/settings/update" {
        if message["params"]["model"].is_string()
            || message["params"]["collaborationMode"]["settings"]["model"].is_string()
        {
            thread.manual = true;
        }
        return Ok(());
    }
    if thread.manual || thread.pending.is_some() {
        return Ok(());
    }
    let params = &mut message["params"];
    let Some(input) = params["input"].as_array() else {
        return Ok(());
    };
    let mut objective = String::new();
    for item in input {
        if item["type"] == "text"
            && let Some(text) = item["text"].as_str()
        {
            objective.push_str(text);
            objective.push('\n');
        }
    }
    let mut demand = Demand::assess(&objective, "", thread.failures);
    demand.image = input
        .iter()
        .any(|item| matches!(item["type"].as_str(), Some("image" | "localImage")));
    let receipt = routing::select(
        catalog,
        prefs,
        &demand,
        allowance,
        history,
        thread.previous.as_ref(),
    )?;
    params["model"] = json!(&receipt.model);
    params["effort"] = json!(&receipt.effort);
    if let Some(settings) = params
        .get_mut("collaborationMode")
        .and_then(|mode| mode.get_mut("settings"))
        .and_then(Value::as_object_mut)
    {
        settings.insert("model".into(), json!(&receipt.model));
        settings.insert("reasoning_effort".into(), json!(&receipt.effort));
    }
    thread.pending = Some(Pending {
        request: message["id"].clone(),
        turn_id: None,
        receipt,
        started: Instant::now(),
        tool_failures: 0,
    });
    Ok(())
}

fn observe(
    message: &Value,
    threads: &mut HashMap<String, Thread>,
    allowance: &mut Option<f64>,
    state: &State,
    history: &mut Vec<Receipt>,
) -> Result<()> {
    let params = &message["params"];
    if message["method"] == "account/rateLimits/updated" {
        if let Some(limit) = routing::remaining(params) {
            *allowance = Some(limit);
        }
        return Ok(());
    }
    if message["method"].is_null() {
        if let Some(thread) = threads.values_mut().find(|t| {
            t.pending
                .as_ref()
                .is_some_and(|p| p.request == message["id"])
        }) {
            if message["error"].is_object() {
                thread.pending = None;
            } else if let Some(pending) = &mut thread.pending {
                pending.turn_id = message["result"]["turn"]["id"].as_str().map(str::to_owned);
            }
        }
        return Ok(());
    }
    let Some(thread) = params["threadId"]
        .as_str()
        .and_then(|id| threads.get_mut(id))
    else {
        return Ok(());
    };
    let Some(pending) = &mut thread.pending else {
        return Ok(());
    };
    match message["method"].as_str() {
        Some("turn/started") => pending.turn_id = params["turn"]["id"].as_str().map(str::to_owned),
        Some("item/completed") if pending.turn_id.as_deref() == params["turnId"].as_str() => {
            let item = &params["item"];
            if item["type"] == "commandExecution"
                && item["exitCode"].as_i64().is_some_and(|code| code != 0)
            {
                pending.tool_failures = pending.tool_failures.saturating_add(1);
            }
        }
        Some("model/rerouted") if pending.turn_id.as_deref() == params["turnId"].as_str() => {
            if let Some(model) = params["toModel"].as_str().filter(|model| identifier(model)) {
                pending.receipt.model = model.to_owned();
            }
        }
        Some("turn/completed") if pending.turn_id.as_deref() == params["turn"]["id"].as_str() => {
            let status = &params["turn"]["status"];
            let mut receipt = pending.receipt.clone();
            thread.failures = match status.as_str() {
                Some("completed") => pending.tool_failures,
                Some("failed") => thread.failures.saturating_add(1).max(pending.tool_failures),
                _ => thread.failures,
            };
            receipt.completed = match status.as_str() {
                Some("completed") => Some(pending.tool_failures == 0),
                Some("failed") => Some(false),
                _ => None,
            };
            receipt.elapsed_ms = Some(pending.started.elapsed().as_millis() as u64);
            routing::record(state, receipt.clone())?;
            history.push(receipt.clone());
            if history.len() > 128 {
                history.remove(0);
            }
            thread.previous = Some(receipt);
            thread.pending = None;
        }
        _ => (),
    }
    Ok(())
}
