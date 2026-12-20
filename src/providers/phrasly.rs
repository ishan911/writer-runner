//! Port of `Services\Humanizers\PhraslyHumanizer`.

use super::{CallError, CallResult, StageUsage, error_body, send_with_retry};
use crate::config::Config;
use reqwest::Client;
use serde_json::{Value, json};
use std::time::Duration;

pub const MODES: [&str; 5] = ["gentle", "light", "balanced", "strong", "max"];

#[derive(Clone)]
pub struct Phrasly {
    http: Client,
    url: String,
    key: String,
    timeout: Duration,
    /// 2 s, 4 s, 8 s in PHP: what Phrasly asks for on 503.
    pub retry_base: Duration,
}

/// `PhraslyHumanizer::mode`: the setting if it is a known mode, else balanced.
pub fn mode(setting: &str) -> &'static str {
    let m = setting.trim().to_lowercase();
    MODES.iter().find(|x| **x == m).copied().unwrap_or("balanced")
}

impl Phrasly {
    pub fn new(http: Client, cfg: &Config) -> Self {
        Self {
            http,
            url: cfg.str("description_writer.humanizer.phrasly.url").unwrap_or("").to_string(),
            key: cfg.str("description_writer.humanizer.phrasly.key").unwrap_or("").to_string(),
            timeout: Duration::from_secs(cfg.int("description_writer.humanizer.phrasly.timeout", 60).max(1) as u64),
            retry_base: Duration::from_secs(2),
        }
    }

    pub async fn humanize(&self, text: &str, mode: &str, usage: &StageUsage) -> CallResult<String> {
        if self.key.is_empty() {
            return Err(CallError::Service("Phrasly is not configured (PHRASLY_API_KEY).".into()));
        }
        let body = json!({"text": text, "mode": mode});
        let res = send_with_retry("Phrasly", 4, self.retry_base, usage, || {
            self.http.post(&self.url).header("x-api-key", &self.key).timeout(self.timeout).json(&body)
        })
        .await?;
        if !res.status().is_success() {
            let status = res.status().as_u16();
            return Err(CallError::Service(format!("Phrasly error {status}: {}", error_body(res).await)));
        }
        let raw = res.text().await.map_err(|e| CallError::Service(format!("Phrasly error: {e}")))?;
        let out = match serde_json::from_str::<Value>(&raw) {
            // is_array() in PHP: an object or a list. The first of text, output,
            // result that is set and not null (??).
            Ok(v @ (Value::Object(_) | Value::Array(_))) => ["text", "output", "result"]
                .iter()
                .map(|k| v.get(*k).cloned().unwrap_or(Value::Null))
                .find(|x| !x.is_null()),
            _ => Some(Value::String(raw)),
        };
        match out {
            Some(Value::String(s)) if !crate::php::trim(&s).is_empty() => Ok(crate::php::trim(&s).to_string()),
            _ => Err(CallError::Service("Phrasly returned no text.".into())),
        }
    }
}
