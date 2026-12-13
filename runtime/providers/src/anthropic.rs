//! The Anthropic Messages API with an authorized Console key. Selecting it is an explicit paid
//! opt-in made by the caller.
use crate::{
    Host, Provider, ProviderError, Reply, Turn, body, client, local::loopback_url, transport, usage,
};
use serde_json::{Value, json};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const ENDPOINT: &str = "https://api.anthropic.com/v1";

pub struct Anthropic {
    endpoint: String,
    key: Option<String>,
}

impl Anthropic {
    /// `AUTOROUTER_ANTHROPIC_ENDPOINT` may only name a loopback server, for tests.
    pub fn from_env() -> Self {
        let endpoint = std::env::var("AUTOROUTER_ANTHROPIC_ENDPOINT")
            .ok()
            .and_then(|url| loopback_url(&url))
            .unwrap_or_else(|| ENDPOINT.to_owned());
        Self {
            endpoint,
            key: std::env::var("ANTHROPIC_API_KEY").ok(),
        }
    }

    fn request(
        &self,
        path: &str,
        body_json: Option<&Value>,
        timeout: Duration,
    ) -> Result<Value, ProviderError> {
        let key = self
            .key
            .as_deref()
            .filter(|key| key.starts_with("sk-ant-api") && !key.chars().any(char::is_whitespace))
            .ok_or_else(|| {
                ProviderError::new(
                    "Set an authorized Anthropic Console API key in ANTHROPIC_API_KEY",
                    None,
                )
            })?;
        let client = client(timeout)?;
        let url = format!("{}{path}", self.endpoint);
        let request = match body_json {
            Some(value) => client.post(url).json(value),
            None => client.get(url).header("content-type", "application/json"),
        };
        let response = request
            .header("x-api-key", key)
            .header("anthropic-version", "2023-06-01")
            .send()
            .map_err(|error| transport(error.is_timeout()))?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let retry = response
                .headers()
                .get("retry-after")
                .and_then(|value| value.to_str().ok())
                .filter(|value| value.len() < 10 && value.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|value| value.parse::<f64>().ok());
            let kind = match status {
                401 | 403 => Some("authentication"),
                404 => Some("model_unavailable"),
                429 => Some("rate_limit"),
                503 | 529 => Some("overloaded"),
                _ => None,
            };
            let mut error = ProviderError::new(format!("Provider returned HTTP {status}"), kind);
            error.limited = status == 429;
            error.reset = retry.map(|wait| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0.0, |now| now.as_secs_f64())
                    + wait
            });
            return Err(error);
        }
        let raw = body(response)
            .ok_or_else(|| ProviderError::new("Provider response exceeded size limit", None))?;
        serde_json::from_slice(&raw).map_err(|_| transport(false))
    }
}

fn invalid() -> ProviderError {
    ProviderError::new(
        "Invalid or unavailable provider response",
        Some("invalid_output"),
    )
}

impl Provider for Anthropic {
    fn status(&mut self, models: bool, host: &mut dyn Host) -> Result<Value, ProviderError> {
        let catalog = if models {
            self.models(host)?
        } else {
            json!([])
        };
        Ok(
            json!({"connection": "connected", "authentication": "api-key", "models": catalog,
            "allowance": null, "automatic": true, "capabilities": ["text-proposals"],
            "session": "idle"}),
        )
    }

    fn models(&mut self, _: &mut dyn Host) -> Result<Value, ProviderError> {
        let mut query = "?limit=100".to_owned();
        let mut catalog = Vec::new();
        for _ in 0..3 {
            let data = self.request(&format!("/models{query}"), None, Duration::from_secs(15))?;
            for model in data["data"].as_array().ok_or_else(invalid)? {
                let id = model["id"].as_str().ok_or_else(invalid)?;
                catalog.push(json!({"model": id, "capabilities": model["capabilities"]}));
            }
            if data["has_more"] != true {
                break;
            }
            let last: String = data["last_id"]
                .as_str()
                .ok_or_else(invalid)?
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                .collect();
            query = format!("?limit=100&after_id={last}");
        }
        Ok(catalog.into())
    }

    fn run(&mut self, turn: &Turn, _: &mut dyn Host) -> Result<Reply, ProviderError> {
        let data = self.request(
            "/messages",
            Some(&json!({"model": turn.model, "max_tokens": turn.max_output,
                "messages": [{"role": "user", "content": turn.prompt}]})),
            turn.timeout,
        )?;
        let tokens = &data["usage"];
        let input = tokens["input_tokens"].as_u64().map(|sent| {
            sent + tokens["cache_read_input_tokens"].as_u64().unwrap_or(0)
                + tokens["cache_creation_input_tokens"].as_u64().unwrap_or(0)
        });
        let text = data["content"]
            .as_array()
            .ok_or_else(invalid)?
            .iter()
            .filter(|part| part["type"] == "text")
            .map(|part| part["text"].as_str().ok_or_else(invalid))
            .collect::<Result<String, _>>()?;
        Ok(Reply {
            text,
            usage: usage(
                &json!(input),
                &tokens["output_tokens"],
                &tokens["cache_read_input_tokens"],
            ),
            thread: None,
        })
    }
}
