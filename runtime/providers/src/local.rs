//! An OpenAI-compatible model server on a literal loopback address.
use crate::{Host, Provider, ProviderError, Reply, Turn, body, client, transport, usage};
use serde_json::{Value, json};
use std::net::IpAddr;
use std::time::Duration;

pub struct Local {
    url: String,
}

/// Accepts only `http://<loopback address>:<port>/v1`.
pub fn loopback_url(value: &str) -> Option<String> {
    let url = reqwest::Url::parse(value).ok()?;
    let host = url.host_str()?.trim_matches(['[', ']']);
    let valid = host.parse::<IpAddr>().ok()?.is_loopback()
        && url.scheme() == "http"
        && url.port_or_known_default().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url.path().trim_end_matches('/') == "/v1";
    valid.then(|| value.trim_end_matches('/').to_owned())
}

fn safe_model(model: &str) -> bool {
    let model = model.to_lowercase();
    !["-cloud", ":cloud", "ollama.com", "http:"]
        .iter()
        .any(|mark| model.contains(mark))
}

fn unavailable() -> ProviderError {
    ProviderError::new("Local endpoint unavailable", None)
}

fn invalid() -> ProviderError {
    ProviderError::new(
        "Invalid or unavailable provider response",
        Some("invalid_output"),
    )
}

impl Local {
    pub fn new(url: &str) -> Result<Self, ProviderError> {
        loopback_url(url).map(|url| Self { url }).ok_or_else(|| {
            ProviderError::new(
                "Choose a literal loopback URL such as http://127.0.0.1:11434/v1",
                None,
            )
        })
    }
}

impl Provider for Local {
    fn status(&mut self, models: bool, host: &mut dyn Host) -> Result<Value, ProviderError> {
        let catalog = if models {
            self.models(host)?
        } else {
            json!([])
        };
        Ok(
            json!({"connection": "connected", "authentication": "loopback", "models": catalog,
            "allowance": null, "automatic": true,
            "capabilities": ["text-proposals", "structured-output"], "session": "idle"}),
        )
    }

    fn models(&mut self, _: &mut dyn Host) -> Result<Value, ProviderError> {
        let response = client(Duration::from_secs(3))?
            .get(format!("{}/models", self.url))
            .header("content-type", "application/json")
            .send()
            .map_err(|error| transport(error.is_timeout()))?;
        if !response.status().is_success() {
            return Err(ProviderError::new(
                format!("Provider returned HTTP {}", response.status().as_u16()),
                None,
            ));
        }
        let data: Value = body(response)
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .ok_or_else(|| transport(false))?;
        Ok(data["data"]
            .as_array()
            .ok_or_else(invalid)?
            .iter()
            .filter_map(|model| model["id"].as_str())
            .filter(|id| safe_model(id))
            .map(|id| json!({"model": id}))
            .collect())
    }

    fn run(&mut self, turn: &Turn, _: &mut dyn Host) -> Result<Reply, ProviderError> {
        if !safe_model(turn.model) {
            return Err(ProviderError::new(
                "Cloud-tagged models are unavailable on the local adapter",
                None,
            ));
        }
        let timed_out = || ProviderError {
            message: "Invalid or unavailable provider response".into(),
            kind: "timeout".into(),
            ..ProviderError::default()
        };
        // Thinking models otherwise spend the whole output budget before the structured result.
        let request = json!({
            "model": turn.model, "messages": [{"role": "user", "content": turn.prompt}],
            "max_tokens": turn.max_output, "stream": false,
            "chat_template_kwargs": {"enable_thinking": false},
            "response_format": {"type": "json_schema", "json_schema": {
                "name": "autorouter_result", "strict": true, "schema": turn.schema}},
        });
        let response = client(turn.timeout)?
            .post(format!("{}/chat/completions", self.url))
            .json(&request)
            .send()
            .map_err(|error| {
                if error.is_timeout() {
                    timed_out()
                } else {
                    unavailable()
                }
            })?;
        if response.status().as_u16() != 200 {
            return Err(ProviderError::new("Local endpoint returned an error", None));
        }
        let data: Value = body(response)
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .ok_or_else(unavailable)?;
        let tokens = &data["usage"];
        Ok(Reply {
            text: data["choices"][0]["message"]["content"]
                .as_str()
                .ok_or_else(invalid)?
                .to_owned(),
            usage: usage(
                &tokens["prompt_tokens"],
                &tokens["completion_tokens"],
                &tokens["prompt_tokens_details"]["cached_tokens"],
            ),
            thread: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_literal_loopback_endpoints_are_accepted() {
        assert!(loopback_url("http://127.0.0.1:11434/v1/").is_some());
        assert!(loopback_url("http://[::1]:8080/v1").is_some());
        for bad in [
            "http://localhost:11434/v1",
            "https://127.0.0.1:1/v1",
            "http://10.0.0.1:1/v1",
            "http://user@127.0.0.1:1/v1",
            "http://127.0.0.1:1/v1?x=1",
            "http://127.0.0.1:1/other",
        ] {
            assert!(loopback_url(bad).is_none(), "{bad}");
        }
    }
}
