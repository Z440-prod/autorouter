//! Provider adapters behind one interface. Credentials stay with the official client or the
//! environment; no adapter follows redirects, uses a proxy or enables paid usage by itself.
// A provider error carries its reported usage and is built once per failed turn.
#![allow(clippy::result_large_err)]

mod anthropic;
mod local;
mod openai;
pub mod serve;

pub use anthropic::Anthropic;
pub use local::{Local, ask, loopback_url};
pub use openai::OpenAi;

use serde_json::{Map, Value, json};
use std::time::Duration;

pub const RESPONSE_LIMIT: u64 = 2_000_000;

/// One structured-proposal request.
pub struct Turn<'a> {
    pub prompt: &'a str,
    pub schema: &'a Value,
    pub model: &'a str,
    pub effort: Option<&'a str>,
    pub max_output: u64,
    pub thread: Option<&'a str>,
    pub timeout: Duration,
}

#[derive(Debug, Default)]
pub struct Reply {
    pub text: String,
    pub usage: Map<String, Value>,
    pub thread: Option<String>,
}

#[derive(Debug, Default)]
pub struct ProviderError {
    pub message: String,
    pub kind: String,
    pub limited: bool,
    pub reset: Option<f64>,
    pub thread: Option<String>,
    pub usage: Map<String, Value>,
}

impl ProviderError {
    pub fn new(message: impl Into<String>, kind: Option<&str>) -> Self {
        Self {
            message: message.into(),
            kind: kind.unwrap_or("provider").into(),
            ..Self::default()
        }
    }

    pub fn to_json(&self) -> Value {
        json!({"message": self.message, "kind": self.kind, "limited": self.limited,
               "reset": self.reset, "thread": self.thread, "usage": self.usage})
    }
}

/// The operator stopped the turn.
#[derive(Debug)]
pub struct Cancelled;

/// What the caller of a running turn can observe and decide.
pub trait Host {
    fn event(&mut self, event: Value);
    /// The running token total of the current turn.
    fn usage(&mut self, usage: &Map<String, Value>);
    /// Runs one mediated tool call and returns success and its output.
    fn tool(&mut self, params: &Value) -> (bool, String);
    /// A redirect instruction, or an error when the operator cancelled.
    fn poll(&mut self) -> Result<Option<String>, Cancelled>;
}

pub trait Provider {
    /// Mediated tools for the following turns; providers without tool support ignore them.
    fn tools(&mut self, _tools: Value) {}

    fn status(&mut self, models: bool, host: &mut dyn Host) -> Result<Value, ProviderError>;
    fn models(&mut self, host: &mut dyn Host) -> Result<Value, ProviderError>;
    fn run(&mut self, turn: &Turn, host: &mut dyn Host) -> Result<Reply, ProviderError>;
}

/// Token counts as the orchestrator records them; absent counts stay null.
pub(crate) fn usage(input: &Value, output: &Value, cached: &Value) -> Map<String, Value> {
    [("input", input), ("output", output), ("cached", cached)]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.clone()))
        .collect()
}

/// First match wins. Only the provider's own words are used; anything unrecognised stays unknown.
pub fn error_kind(text: &str) -> Option<&'static str> {
    let kinds = [
        (
            "context_exhausted",
            r"contextwindowexceeded|context_length_exceeded|context window|prompt is too long",
        ),
        (
            "subscription_exhausted",
            r"usagelimit|usage limit|usage_limit",
        ),
        ("rate_limit", r"\b429\b|rate_?limit|too many requests"),
        ("overloaded", r"overloaded|\b(?:503|529)\b|server_?busy"),
        (
            "authentication",
            r"\b40[13]\b|unauthenticated|unauthorized|expired token",
        ),
        (
            "model_unavailable",
            r"model_not_found|model not found|unsupported model|model .{0,60}does not exist",
        ),
        ("process_exit", r"disconnected"),
        (
            "transport",
            r"connection (?:refused|reset|error)|network|name resolution|unreachable",
        ),
    ];
    let text = text.to_lowercase();
    kinds
        .into_iter()
        .find(|(_, pattern)| regex::Regex::new(pattern).is_ok_and(|p| p.is_match(&text)))
        .map(|(kind, _)| kind)
}

pub(crate) fn client(timeout: Duration) -> Result<reqwest::blocking::Client, ProviderError> {
    reqwest::blocking::Client::builder()
        .timeout(timeout)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| transport(false))
}

pub(crate) fn transport(timed_out: bool) -> ProviderError {
    ProviderError::new(
        "Provider transport or JSON response failed",
        Some(if timed_out { "timeout" } else { "transport" }),
    )
}

/// Reads at most the response limit; larger bodies are refused.
pub(crate) fn body(response: reqwest::blocking::Response) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut data = Vec::new();
    response
        .take(RESPONSE_LIMIT + 1)
        .read_to_end(&mut data)
        .ok()?;
    (data.len() as u64 <= RESPONSE_LIMIT).then_some(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_are_classified_from_the_provider_words_only() {
        assert_eq!(error_kind("HTTP 429"), Some("rate_limit"));
        assert_eq!(
            error_kind("usageLimitExceeded"),
            Some("subscription_exhausted")
        );
        assert_eq!(error_kind("Stream DISCONNECTED"), Some("process_exit"));
        assert_eq!(error_kind("error 4290"), None);
    }
}
