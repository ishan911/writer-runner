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

/// Everything sent besides the text: `PhraslyHumanizer::options`. Phrasly's
/// own settings (Danny, bsfg Basecamp 2026-12-22), Phrasly Ultra only.
#[derive(Debug, Clone, PartialEq)]
pub struct Opts {
    pub mode: &'static str,
    /// longer or shorter.
    pub sentence_length: &'static str,
    pub cleaner_grammar: bool,
    pub proofread: bool,
}

impl Opts {
    pub fn from(s: &crate::writer::settings::Settings) -> Self {
        let l = s.string("phrasly_sentence_length").trim().to_lowercase();
        Self {
            mode: mode(&s.string("phrasly_mode")),
            sentence_length: if l == "longer" { "longer" } else { "shorter" },
            cleaner_grammar: s.bool("phrasly_cleaner_grammar"),
            proofread: s.bool("phrasly_proofread"),
        }
    }

    /// `PhraslyHumanizer::cacheTag`, like "balanced:shorter:11": the result
    /// cache is shared with Laravel, so the key must be the same string.
    pub fn cache_tag(&self) -> String {
        format!("{}:{}:{}{}", self.mode, self.sentence_length, self.cleaner_grammar as u8, self.proofread as u8)
    }

    /// `PhraslyHumanizer::describe`, for the run log.
    pub fn describe(&self) -> String {
        let mut parts = vec![self.mode.to_string(), format!("{} sentences", self.sentence_length)];
        if self.cleaner_grammar {
            parts.push("cleaner grammar".into());
        }
        if self.proofread {
            parts.push("proofread".into());
        }
        parts.join(", ")
    }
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

    pub async fn humanize(&self, text: &str, o: &Opts, usage: &StageUsage) -> CallResult<String> {
        if self.key.is_empty() {
            return Err(CallError::Service("Phrasly is not configured (PHRASLY_API_KEY).".into()));
        }
        let body = json!({"text": text, "mode": o.mode, "sentence_length": o.sentence_length, "cleaner_grammar": o.cleaner_grammar, "proofread": o.proofread});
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
