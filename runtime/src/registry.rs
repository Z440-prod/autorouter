use crate::rpc::{Result, Rpc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const TTL_SECONDS: u64 = 900;
const MAX_FILE: u64 = 2 * 1024 * 1024;
const ASTRA: &str = "gpt-6.3-astra";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub model: String,
    pub display_name: String,
    #[serde(default)]
    pub supported_reasoning_efforts: Vec<Effort>,
    #[serde(default)]
    pub default_reasoning_effort: Option<String>,
    #[serde(default)]
    pub input_modalities: Vec<String>,
    #[serde(default)]
    pub service_tiers: Vec<Tier>,
    #[serde(default)]
    pub default_service_tier: Option<String>,
    #[serde(default)]
    pub details: Option<ModelDetails>,
    #[serde(default)]
    pub supports_persistent: Option<bool>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default, skip_serializing)]
    hidden: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelDetails {
    context_window: Option<u64>,
    max_context_window: Option<u64>,
    pub(crate) effective_context_window: Option<u64>,
    default_auto_compact_token_limit: Option<u64>,
    pub tool_mode: Option<String>,
}

impl ModelDetails {
    fn from_codex(info: &Value) -> Self {
        let configured_window = info["context_window"].as_u64().filter(|n| *n > 0);
        let max_context_window = info["max_context_window"].as_u64().filter(|n| *n > 0);
        let context_window = configured_window.or(max_context_window);
        let config_limit = info["auto_compact_token_limit"].as_u64();
        let percent = info["effective_context_window_percent"]
            .as_u64()
            .filter(|value| (1..=100).contains(value));
        // Match ModelInfo in the pinned Codex protocol, independent of user overrides.
        let default_auto_compact_token_limit = context_window
            .map(|window| window.saturating_mul(9) / 10)
            .map(|limit| config_limit.map_or(limit, |configured| limit.min(configured)))
            .or(config_limit);
        Self {
            context_window,
            max_context_window,
            effective_context_window: context_window
                .zip(percent)
                .map(|(window, percent)| window.saturating_mul(percent) / 100),
            default_auto_compact_token_limit,
            tool_mode: info["tool_mode"]
                .as_str()
                .filter(|mode| identifier(mode))
                .map(str::to_owned),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Effort {
    pub reasoning_effort: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Tier {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Catalog {
    pub provider: String,
    pub authentication: String,
    pub models: Vec<Model>,
    pub catalog_override: bool,
    pub fetched_at: u64,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Preferences {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub speed: Option<String>,
    pub code: Option<bool>,
    pub reserve: Option<u8>,
}

pub struct Selection<'a> {
    pub model: &'a Model,
    pub effort: Option<&'a str>,
    pub speed: &'a str,
    pub source: &'static str,
}

pub fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 160
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.:/".contains(&c))
}

impl Catalog {
    pub fn add_details(&mut self, raw: &Value) -> Result<()> {
        let details = raw["models"]
            .as_array()
            .ok_or("Malformed Codex model details")?;
        for model in &mut self.models {
            model.details = details
                .iter()
                .find(|item| item["slug"].as_str() == Some(&model.model))
                .map(ModelDetails::from_codex);
        }
        Ok(())
    }

    pub async fn discover(rpc: &mut Rpc, config: &Value) -> Result<Self> {
        let account = rpc
            .call("account/read", json!({"refreshToken": false}))
            .await?;
        let auth = account["account"]["type"].as_str().unwrap_or("signed-out");
        if auth != "chatgpt" {
            return Err("Native AutoRouter requires an existing ChatGPT login".into());
        }
        let provider = config["model_provider"].as_str().unwrap_or("openai");
        let catalog_override = !config["model_catalog_json"].is_null();
        let mut seen = HashSet::new();
        let mut cursors = HashSet::new();
        let mut models = Vec::new();
        let mut cursor = None::<String>;
        for _ in 0..16 {
            let response = rpc
                .call(
                    "model/list",
                    json!({"cursor": cursor, "limit": 100, "includeHidden": false}),
                )
                .await?;
            let page: Vec<Model> = serde_json::from_value(response["data"].clone())
                .map_err(|_| "Invalid provider model catalog")?;
            for mut model in page {
                if model.hidden || !identifier(&model.model) || !seen.insert(model.model.clone()) {
                    continue;
                }
                model.display_name = model
                    .display_name
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(160)
                    .collect();
                model
                    .supported_reasoning_efforts
                    .retain(|effort| identifier(&effort.reasoning_effort));
                model.service_tiers.retain(|tier| identifier(&tier.id));
                if model
                    .supported_reasoning_efforts
                    .iter()
                    .any(|effort| effort.reasoning_effort == "persistent")
                {
                    model.supports_persistent = Some(true);
                }
                models.push(model);
            }
            let next = match response.get("nextCursor") {
                None | Some(Value::Null) => break,
                Some(Value::String(next)) if next.len() <= 2048 => next,
                _ => return Err("Invalid App Server pagination cursor".into()),
            };
            if !cursors.insert(next.to_owned()) {
                return Err("App Server repeated a model pagination cursor".into());
            }
            cursor = Some(next.to_owned());
        }
        if cursors.len() == 16 {
            return Err("App Server model catalog exceeded the page limit".into());
        }
        if models.is_empty() {
            return Err("The provider advertised no visible models".into());
        }
        Ok(Self {
            provider: provider.into(),
            authentication: auth.into(),
            models,
            catalog_override,
            fetched_at: now(),
        })
    }

    pub fn fresh(&self) -> bool {
        now()
            .checked_sub(self.fetched_at)
            .is_some_and(|age| age < TTL_SECONDS)
    }

    pub fn select<'a>(
        &'a self,
        prefs: &'a Preferences,
        config: &'a Value,
    ) -> Result<Selection<'a>> {
        let configured = config["model"].as_str();
        let (pin, source) = match prefs.model.as_deref() {
            Some("auto") => (None, "automatic"),
            Some(pin) => (Some(pin), "pinned"),
            None if configured.is_some() => (configured, "configured"),
            None => (None, "automatic"),
        };
        let model = if let Some(pin) = pin {
            self.models
                .iter()
                .find(|model| model.model == pin)
                .ok_or("The pinned model is absent from the current catalog")?
        } else {
            self.models
                .iter()
                .find(|model| {
                    !self.catalog_override && self.provider == "openai" && model.model == ASTRA
                })
                .or_else(|| self.models.iter().find(|model| model.is_default))
                .ok_or("The provider did not advertise a default model")?
        };
        let effort = prefs
            .effort
            .as_deref()
            .or_else(|| {
                (configured == Some(model.model.as_str()))
                    .then(|| config["model_reasoning_effort"].as_str())
                    .flatten()
            })
            .or(model.default_reasoning_effort.as_deref());
        if effort.is_some_and(|effort| {
            !model
                .supported_reasoning_efforts
                .iter()
                .any(|e| e.reasoning_effort == effort)
        }) {
            return Err("The selected model does not advertise this reasoning effort".into());
        }
        let speed = prefs.speed.as_deref().unwrap_or("standard");
        let speed = if speed == "standard" {
            speed
        } else {
            model
                .service_tiers
                .iter()
                .find(|tier| tier.id == speed)
                .or_else(|| {
                    let mut matching = model
                        .service_tiers
                        .iter()
                        .filter(|tier| tier.name.eq_ignore_ascii_case(speed));
                    matching.next().filter(|_| matching.next().is_none())
                })
                .map(|tier| tier.id.as_str())
                .ok_or("The selected model does not advertise this inference tier")?
        };
        Ok(Selection {
            model,
            effort,
            speed,
            source,
        })
    }
}

/// Report only metered windows. Account identifiers, credit balances and raw provider data stay in Codex.
pub fn usage_view(value: &Value) -> Value {
    let estimated = value["rateLimitsByLimitId"].as_object();
    let mut windows = BTreeMap::new();
    if let Some(limits) = estimated.filter(|limits| !limits.is_empty()) {
        for (key, entry) in limits
            .iter()
            .filter(|(key, entry)| identifier(key) && entry.is_object())
        {
            windows.insert(key.as_str(), limited_windows(entry));
        }
    } else if value["rateLimits"].is_object() {
        windows.insert("codex", limited_windows(&value["rateLimits"]));
    }
    json!({"ordinaryUsageAllowed": value["ordinaryUsageAllowed"].as_bool(),
           "includedOnlyEligible": included_only(value), "windows": windows})
}

fn limited_windows(entry: &Value) -> Vec<Value> {
    ["primary", "secondary"].into_iter().filter_map(|key| {
        let window = &entry[key];
        window["usedPercent"].as_f64().map(|used| json!({"usedPercent":used,
            "windowDurationMins": window["windowDurationMins"].as_u64(), "resetsAt": window["resetsAt"].as_u64()}))
    }).collect()
}

/// Seconds until every spent window has reset, when the provider says when that is.
pub fn exhausted_for(value: &Value) -> Option<u64> {
    let entries: Vec<&Value> = match value["rateLimitsByLimitId"].as_object() {
        Some(limits) if !limits.is_empty() => limits.values().collect(),
        _ => vec![&value["rateLimits"]],
    };
    entries
        .into_iter()
        .flat_map(|entry| [&entry["primary"], &entry["secondary"]])
        .filter(|window| window["usedPercent"].as_f64().is_some_and(|u| u >= 100.0))
        .filter_map(|window| window["resetsAt"].as_u64())
        .max()
        .and_then(|reset| reset.checked_sub(now()))
}

/// True when no credit balance exists that could pay for work past the included windows.
/// An exhausted account that passes this is merely rejected by the provider, never billed.
pub fn spend_free(value: &Value) -> bool {
    let entries: Vec<&Value> = match value["rateLimitsByLimitId"].as_object() {
        Some(limits) if !limits.is_empty() => limits.values().collect(),
        _ => vec![&value["rateLimits"]],
    };
    entries.into_iter().all(|entry| {
        entry["credits"]["hasCredits"].as_bool() == Some(false)
            && entry["credits"]["unlimited"].as_bool() == Some(false)
    })
}

pub fn included_only(value: &Value) -> bool {
    fn safe(entry: &Value) -> bool {
        entry["credits"]["hasCredits"].as_bool() == Some(false)
            && entry["credits"]["unlimited"].as_bool() == Some(false)
            && entry["rateLimitReachedType"].is_null()
            && entry["spendControlReached"].as_bool() != Some(true)
            && ["primary", "secondary"].into_iter().all(|key| {
                entry[key]["usedPercent"]
                    .as_f64()
                    .is_none_or(|used| (0.0..100.0).contains(&used))
            })
            && ["primary", "secondary"]
                .into_iter()
                .any(|key| entry[key]["usedPercent"].is_number())
    }
    value["ordinaryUsageAllowed"].as_bool() == Some(true)
        && match value["rateLimitsByLimitId"]
            .as_object()
            .filter(|limits| !limits.is_empty())
        {
            Some(limits) => limits.contains_key("codex") && limits.values().all(safe),
            None => safe(&value["rateLimits"]),
        }
}

pub struct State(PathBuf);

impl State {
    pub fn open(path: PathBuf) -> Result<Self> {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700).create(&path)?;
        let meta = fs::symlink_metadata(&path)?;
        if !meta.is_dir()
            || meta.uid() != rustix::process::geteuid().as_raw()
            || meta.permissions().mode() & 0o077 != 0
        {
            return Err("AutoRouter state directory is not private".into());
        }
        Ok(Self(path))
    }

    pub fn lock_preferences(&self) -> Result<File> {
        use std::os::unix::fs::OpenOptionsExt;

        let lock = File::options()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(self.0.join("preferences.lock"))?;
        lock.lock()?;
        Ok(lock)
    }

    pub fn clear_catalog(&self) -> Result<()> {
        match fs::remove_file(self.0.join("openai-models.json")) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn load<T: for<'a> Deserialize<'a>>(&self, name: &str) -> Result<Option<T>> {
        let path = self.0.join(name);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if !meta.is_file()
            || meta.uid() != rustix::process::geteuid().as_raw()
            || meta.permissions().mode() & 0o077 != 0
            || meta.len() > MAX_FILE
        {
            return Err("AutoRouter state file is not a bounded private file".into());
        }
        let mut data = Vec::new();
        File::open(path)?
            .take(MAX_FILE + 1)
            .read_to_end(&mut data)?;
        if data.len() as u64 > MAX_FILE {
            return Err("AutoRouter state file exceeds the size limit".into());
        }
        Ok(Some(
            serde_json::from_slice(&data).map_err(|_| "Malformed AutoRouter state file")?,
        ))
    }

    pub fn save(&self, name: &str, value: &impl Serialize) -> Result<()> {
        let data = serde_json::to_vec(value)?;
        if data.len() as u64 > MAX_FILE {
            return Err("AutoRouter state exceeds the size limit".into());
        }
        let mut temp = tempfile::NamedTempFile::new_in(&self.0)?;
        temp.write_all(&data)?;
        temp.as_file().sync_all()?;
        temp.persist(self.0.join(name))?;
        File::open(&self.0)?.sync_all()?;
        Ok(())
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str, default: bool) -> Model {
        serde_json::from_value(json!({
            "model":id, "displayName":id, "isDefault":default, "defaultReasoningEffort":"high",
            "supportedReasoningEfforts":[{"reasoningEffort":"high"}],
            "serviceTiers":[{"id":"priority","name":"Fast"}]
        }))
        .unwrap()
    }

    fn catalog() -> Catalog {
        Catalog {
            provider: "openai".into(),
            authentication: "chatgpt".into(),
            models: vec![model("gpt-6.2-astra", true), model(ASTRA, false)],
            catalog_override: false,
            fetched_at: now(),
        }
    }

    #[test]
    fn exact_astra_preference_and_pins() {
        let config = json!({"model":"gpt-6.2-astra", "model_reasoning_effort":"high"});
        let mut catalog = catalog();
        let fallback = Preferences::default();
        assert_eq!(
            catalog.select(&fallback, &config).unwrap().model.model,
            "gpt-6.2-astra"
        );
        let prefs = Preferences {
            model: Some("auto".into()),
            ..Preferences::default()
        };
        assert_eq!(catalog.select(&prefs, &config).unwrap().model.model, ASTRA);
        catalog.catalog_override = true;
        assert_eq!(
            catalog.select(&prefs, &config).unwrap().model.model,
            "gpt-6.2-astra"
        );
        catalog.models.pop();
        let pin = Preferences {
            model: Some(ASTRA.into()),
            ..Preferences::default()
        };
        assert!(catalog.select(&pin, &config).is_err());
    }

    #[test]
    fn only_advertised_efforts_and_tiers() {
        let catalog = catalog();
        let config = json!({});
        let mut prefs = Preferences {
            effort: Some("persistent".into()),
            speed: Some("ultrafast".into()),
            ..Preferences::default()
        };
        assert!(catalog.select(&prefs, &config).is_err());
        prefs.effort = Some("high".into());
        assert!(catalog.select(&prefs, &config).is_err());
        prefs.speed = Some("priority".into());
        assert_eq!(catalog.select(&prefs, &config).unwrap().speed, "priority");
    }

    #[test]
    fn catalog_details_match_exact_slug_and_codex_default_limits() {
        let mut catalog = catalog();
        catalog
            .add_details(&json!({"models":[{"slug":ASTRA,"context_window":272000,
                "max_context_window":872000,"effective_context_window_percent":95,
                "auto_compact_token_limit":260000,"tool_mode":"code_mode_only"},
                {"slug":"unlisted", "context_window":1}]}))
            .unwrap();
        assert!(catalog.models[0].details.is_none());
        let details = catalog.models[1].details.as_ref().unwrap();
        assert_eq!(details.effective_context_window, Some(258400));
        assert_eq!(details.default_auto_compact_token_limit, Some(244800));
        assert_eq!(details.tool_mode.as_deref(), Some("code_mode_only"));
    }

    #[test]
    fn usage_rejects_spillover_and_never_renders_account_metadata() {
        let mut usage = json!({"ordinaryUsageAllowed":true,"accountId":"fixture-account",
            "rateLimits":{"credits":{"hasCredits":false,"unlimited":false,"balance":"fixture-balance"},
            "primary":{"usedPercent":35,"resetsAt":987654,"other":"fixture-secret"}}});
        assert!(included_only(&usage));
        let out = usage_view(&usage).to_string();
        assert!(!out.contains("fixture"));
        assert!(out.contains("987654"));
        usage["rateLimits"]["credits"]["hasCredits"] = json!(true);
        assert!(!included_only(&usage));
        usage["rateLimits"]["credits"]["hasCredits"] = json!(false);
        usage["rateLimits"]["primary"]["usedPercent"] = json!(100);
        assert!(!included_only(&usage));
        assert!(!included_only(&json!({"ordinaryUsageAllowed":true})));
    }

    #[test]
    fn cache_expiry_and_private_atomic_replacement() {
        let temp = tempfile::tempdir().unwrap();
        let state = State::open(temp.path().join("private")).unwrap();
        let mut catalog = catalog();
        state.save("cache.json", &catalog).unwrap();
        let path = state.path().join("cache.json");
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        assert!(
            state
                .load::<Catalog>("cache.json")
                .unwrap()
                .unwrap()
                .fresh()
        );
        catalog.fetched_at = now() - TTL_SECONDS;
        state.save("cache.json", &catalog).unwrap();
        assert!(
            !state
                .load::<Catalog>("cache.json")
                .unwrap()
                .unwrap()
                .fresh()
        );
        std::os::unix::fs::symlink(&path, state.path().join("symlink.json")).unwrap();
        assert!(state.load::<Catalog>("symlink.json").is_err());
    }
}
