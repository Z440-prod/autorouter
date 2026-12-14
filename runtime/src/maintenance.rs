//! The timer-driven maintenance: the upstream release check and the weekly model probe.
//! Neither builds anything, and the probe runs only on included subscription usage.

use super::{Result, connect, engine_command, live, print_json, require_included, state};
use serde_json::{Map, Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const RELEASES: &str = "https://api.github.com/repos/openai/codex/releases/latest";
const PAGE: &str = "https://github.com/openai/codex/releases/tag/";
const EXPECTED: &str = r#"{"total":18,"missing":["b","d"]}"#;
const INTERVAL: f64 = 7.0 * 86400.0;

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

fn numbers(version: &str) -> Option<Vec<u64>> {
    version.split('.').map(|part| part.parse().ok()).collect()
}

/// `update check|automatic`. A newer release is reported, never downloaded or built: the engine
/// is pinned by version and checksum in `stage-velocity-codex.sh`, so adopting it is a reviewed
/// change. Nothing accumulates on disk.
pub(super) fn update(automatic: bool) -> Result<()> {
    let installed = engine_command()?.arg("--version").output()?;
    if !installed.status.success() {
        return Err("The installed engine did not report a version".into());
    }
    let installed = String::from_utf8_lossy(&installed.stdout)
        .trim()
        .trim_start_matches("codex-cli ")
        .to_owned();
    let url = env::var("AUTOROUTER_RELEASE_API").unwrap_or_else(|_| RELEASES.into());
    let response = std::process::Command::new("curl")
        .args(["--silent", "--show-error", "--fail", "--max-time", "15"])
        .args(["--max-filesize", "4000000", "--", &url])
        .stdin(Stdio::null())
        .output()?;
    if !response.status.success() {
        return Err(format!(
            "The release check failed: {}",
            String::from_utf8_lossy(&response.stderr).trim()
        )
        .into());
    }
    let release: Value = serde_json::from_slice(&response.stdout)?;
    let tag = release["tag_name"].as_str().unwrap_or_default();
    let latest = tag.strip_prefix("rust-v").unwrap_or_default();
    if numbers(latest).is_none_or(|v| v.len() != 3)
        || release["html_url"] != format!("{PAGE}{tag}")
        || release["prerelease"] != false
        || release["draft"] != false
    {
        return Err("Unexpected upstream release metadata".into());
    }
    let report = json!({"installed": installed, "latestStable": latest,
        "releaseNotes": release["html_url"]});
    if automatic {
        let newer = numbers(latest) > numbers(&installed);
        state()?.save(
            "engine-release.json",
            &json!({"checkedAt": now() as u64, "newer": newer, "release": report}),
        )?;
        if newer {
            println!(
                "Codex {latest} is available; this release pins {installed}. Adopting it is a reviewed change."
            );
        } else {
            println!("AutoRouter is on the current stable version.");
        }
        return Ok(());
    }
    print_json(&report)
}

/// The version encoded in a model ID such as `gpt-6.1-terra`.
fn family(model: &str) -> Option<(&str, Vec<u64>)> {
    let (version, family) = model.strip_prefix("gpt-")?.rsplit_once('-')?;
    if !["luna", "terra", "sol", "astra"].contains(&family) {
        return None;
    }
    let mut version = numbers(version)?;
    while version.last() == Some(&0) {
        version.pop();
    }
    Some((family, version))
}

struct Candidate {
    model: String,
    family: Option<(String, Vec<u64>)>,
    effort: String,
}

/// One turn without tools in an empty directory, on the operator's included usage.
async fn turn(model: &str, effort: Option<&str>, prompt: &str) -> Result<(i32, Vec<Value>)> {
    let work = tempfile::Builder::new()
        .prefix("autorouter-eval-")
        .tempdir()?;
    let mut command = engine_command()?;
    command
        .args(["--no-daemon", "--ask-for-approval", "never"])
        .args([
            "-c",
            "forced_login_method=\"chatgpt\"",
            "-c",
            "model_provider=\"openai\"",
        ])
        .args([
            "exec",
            "--sandbox",
            "read-only",
            "--skip-git-repo-check",
            "--ephemeral",
        ])
        .arg("-C")
        .arg(work.path())
        .args(["--json", "--model", model]);
    if let Some(effort) = effort {
        command.args(["-c", &format!("model_reasoning_effort={}", json!(effort))]);
    }
    command.args(["--", prompt]);
    let child = tokio::process::Command::from(command)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(Duration::from_secs(60), child)
        .await
        .map_err(|_| "The probe timed out")??;
    let events = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| line.starts_with('{'))
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    Ok((out.status.code().unwrap_or(-1), events))
}

fn completed_usage(events: &[Value]) -> Option<&Value> {
    events
        .iter()
        .find(|e| e["type"] == "turn.completed")
        .and_then(|e| e.get("usage"))
}

fn items(events: &[Value]) -> impl Iterator<Item = &Value> {
    events
        .iter()
        .filter(|e| e["type"] == "item.completed")
        .map(|e| &e["item"])
}

async fn probe(model: &str, effort: &str) -> Value {
    let prompt = "Output only a JSON object. Set \"total\" to the sum of [3, 7, 8]. Set \"missing\" \
                  to the letters of [\"a\",\"b\",\"c\",\"d\"] absent from [\"a\",\"c\"], in that order. Use no tools.";
    let start = std::time::Instant::now();
    let Ok((code, events)) = turn(model, Some(effort), prompt).await else {
        return json!({"passed": null, "error": "probe unavailable"});
    };
    // Transport and quota failures leave the last verified default unchanged.
    let (0, Some(usage)) = (code, completed_usage(&events)) else {
        return json!({"passed": null, "error": "inference did not complete", "exitCode": code});
    };
    let answer = items(&events)
        .filter(|i| i["type"] == "agent_message")
        .last()
        .and_then(|i| serde_json::from_str::<Value>(i["text"].as_str()?).ok());
    let tool_free =
        items(&events).all(|i| i["type"] == "agent_message" || i["type"] == "reasoning");
    let correct = answer == serde_json::from_str(EXPECTED).ok();
    json!({"passed": tool_free && correct, "usage": usage,
        "elapsedSeconds": (start.elapsed().as_secs_f64() * 1000.0).round() / 1000.0})
}

fn record(data: &mut Value, chosen: &Candidate, members: &[Candidate], measured: &Value) {
    let mut entry = measured.clone();
    entry["evaluatedAt"] = now().into();
    entry["effort"] = chosen.effort.clone().into();
    data["checks"][&chosen.model] = entry;
    let Some((family, version)) = &chosen.family else {
        return;
    };
    let previous = data["families"][family]["current"]
        .as_str()
        .map(str::to_owned);
    let version_of = |name: &str| {
        members
            .iter()
            .find(|m| m.model == name)
            .and_then(|m| m.family.as_ref().map(|f| f.1.clone()))
    };
    if !data["families"][family].is_object() {
        data["families"][family] = json!({});
    }
    if measured["passed"] == true {
        let newer = previous
            .as_deref()
            .and_then(version_of)
            .is_none_or(|v| *version > v);
        if previous.as_deref() != Some(chosen.model.as_str()) && newer {
            data["families"][family]["current"] = chosen.model.clone().into();
            data["families"][family]["previous"] = previous.map_or(Value::Null, Value::from);
        }
    } else if previous.as_deref() == Some(chosen.model.as_str()) {
        let fallback = data["families"][family]
            .as_object_mut()
            .and_then(|m| m.remove("previous"));
        let verified: Vec<&Candidate> = members
            .iter()
            .filter(|m| m.family.as_ref().is_some_and(|f| f.0 == *family))
            .filter(|m| data["checks"][&m.model]["passed"] == true)
            .collect();
        let next = fallback
            .as_ref()
            .and_then(Value::as_str)
            .filter(|name| verified.iter().any(|m| m.model == *name))
            .map(str::to_owned)
            .or_else(|| {
                verified
                    .iter()
                    .max_by_key(|m| m.family.as_ref().map(|f| f.1.clone()))
                    .map(|m| m.model.clone())
            });
        data["families"][family]["current"] = next.map_or(Value::Null, Value::from);
    }
}

fn codex_home() -> Result<PathBuf> {
    Ok(match env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => super::home()?.join(".codex"),
    })
}

fn read(path: &Path) -> Value {
    fs::read(path)
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .filter(|v| v["version"] == 1 && v["families"].is_object() && v["checks"].is_object())
        .unwrap_or_else(|| json!({"version": 1, "families": {}, "checks": {}}))
}

/// `models evaluate`: at most one bounded capability probe per run.
pub(super) async fn evaluate() -> Result<()> {
    use std::io::Write;
    let directory = codex_home()?.join("autorouter");
    fs::create_dir_all(&directory)?;
    let lease = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(directory.join("evaluation.lock"))?;
    rustix::fs::flock(&lease, rustix::fs::FlockOperation::NonBlockingLockExclusive)
        .map_err(|_| "Another evaluation is running")?;
    let state = state()?;
    let mut rpc = connect(&state, false).await?;
    let (_, catalog) = live(&state, &mut rpc, false).await?;
    // Never probe on usage that could be billed.
    require_included(&mut rpc).await?;
    rpc.close().await;
    let order = ["low", "medium", "high", "xhigh", "max"];
    let mut members: Vec<Candidate> = catalog
        .models
        .iter()
        .filter(|m| m.input_modalities.iter().any(|i| i == "text"))
        .filter_map(|m| {
            let effort = order.iter().find(|e| {
                m.supported_reasoning_efforts
                    .iter()
                    .any(|s| s.reasoning_effort == **e)
            })?;
            Some(Candidate {
                model: m.model.clone(),
                family: family(&m.model).map(|(f, v)| (f.to_owned(), v)),
                effort: (*effort).to_owned(),
            })
        })
        .collect();
    members.sort_by(|a, b| {
        let version = |c: &Candidate| c.family.as_ref().map(|f| f.1.clone()).unwrap_or_default();
        version(b).cmp(&version(a))
    });
    let path = directory.join("verified-models.json");
    let mut data = read(&path);
    let checked = |data: &Value, m: &Candidate| data["checks"][&m.model]["evaluatedAt"].as_f64();
    let index = members
        .iter()
        .position(|m| data["checks"].get(&m.model).is_none())
        .or_else(|| {
            (0..members.len())
                .min_by(|a, b| {
                    checked(&data, &members[*a])
                        .unwrap_or(0.0)
                        .total_cmp(&checked(&data, &members[*b]).unwrap_or(0.0))
                })
                .filter(|i| now() - checked(&data, &members[*i]).unwrap_or(0.0) >= INTERVAL)
        });
    let Some(index) = index else {
        println!("No model probe is due.");
        return Ok(());
    };
    let chosen = &members[index];
    let measured = probe(&chosen.model, &chosen.effort).await;
    if !measured["passed"].is_null() {
        record(&mut data, chosen, &members, &measured);
        let mut file = tempfile::NamedTempFile::new_in(&directory)?;
        file.write_all(&serde_json::to_vec(&data)?)?;
        file.as_file().sync_all()?;
        file.persist(&path)?;
    }
    let mut report = Map::from_iter([("model".to_owned(), Value::from(chosen.model.clone()))]);
    report.extend(measured.as_object().cloned().unwrap_or_default());
    report.insert("families".into(), data["families"].clone());
    print_json(&report.into())
}

/// `models benchmark MODEL`: one tiny read-only turn.
pub(super) async fn benchmark(model: &str) -> Result<()> {
    let state = state()?;
    let mut rpc = connect(&state, false).await?;
    let (_, catalog) = live(&state, &mut rpc, false).await?;
    if !catalog.models.iter().any(|m| m.model == model) {
        return Err("Choose a visible provider model from autorouter models".into());
    }
    require_included(&mut rpc).await?;
    rpc.close().await;
    let start = std::time::Instant::now();
    let (code, events) = turn(model, None, "Reply with exactly AUTOROUTER_SMOKE_OK.").await?;
    let usage = completed_usage(&events);
    let passed = code == 0
        && usage.is_some()
        && items(&events).any(|i| {
            i["type"] == "agent_message"
                && i["text"].as_str().unwrap_or("").trim() == "AUTOROUTER_SMOKE_OK"
        });
    print_json(&json!({"model": model, "passed": passed, "exitCode": code,
        "elapsedSeconds": (start.elapsed().as_secs_f64() * 1000.0).round() / 1000.0,
        "usage": usage}))?;
    if !passed {
        std::process::exit(1);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_current_model_falls_back_to_a_verified_one() {
        let candidate = |model: &str| Candidate {
            model: model.into(),
            family: family(model).map(|(f, v)| (f.to_owned(), v)),
            effort: "low".into(),
        };
        let members = [candidate("gpt-6.1-sol"), candidate("gpt-6-sol")];
        let mut data = json!({"families": {}, "checks": {}});
        record(&mut data, &members[1], &members, &json!({"passed": true}));
        record(&mut data, &members[0], &members, &json!({"passed": true}));
        assert_eq!(data["families"]["sol"]["current"], "gpt-6.1-sol");
        record(&mut data, &members[0], &members, &json!({"passed": false}));
        assert_eq!(data["families"]["sol"]["current"], "gpt-6-sol");
        assert_eq!(family("gpt-6.0-sol"), family("gpt-6-sol"));
        assert!(numbers("0.200.0") > numbers("0.177.4"));
    }
}
