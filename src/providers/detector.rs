//! The site's AI detector: ports of `AiDetection\GptZeroDetector` (prod) and
//! `AiDetection\PhraslyDetector` (dev), and `AiDetectionResult`.
//!
//! Originality and Sapling are not ported: no site uses them
//! (bsfg spec/writer-runner.md). A site set to one gets a clear error, never a
//! silent 0%.

use super::{CallError, CallResult, StageUsage, error_body, send_with_retry};
use crate::config::{Config, as_float};
use reqwest::Client;
use serde_json::{Map, Value, json};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub struct Detection {
    pub score: i64,
    /// {ai, mixed, human, verdict} for GPTZero; None for a single-score detector.
    pub classes: Option<Value>,
}

#[derive(Clone)]
pub struct Detector {
    http: Client,
    pub name: String,
    key: String,
    url: String,
    timeout: Duration,
    pub retry_base: Duration,
}

impl Detector {
    pub fn new(http: Client, cfg: &Config) -> Self {
        let name = cfg.str("ai_detection.driver").unwrap_or("null").to_string();
        Self {
            http,
            key: cfg.str(&format!("ai_detection.drivers.{name}.key")).unwrap_or("").to_string(),
            url: cfg.str(&format!("ai_detection.drivers.{name}.url")).unwrap_or("").to_string(),
            timeout: Duration::from_secs(cfg.int("ai_detection.timeout", 30).max(1) as u64),
            name,
            retry_base: Duration::from_secs(1),
        }
    }

    pub async fn detect(&self, text: &str, usage: &StageUsage) -> CallResult<Detection> {
        let body = match self.name.as_str() {
            // NullDetector: checks nothing. SiteAiDetector refuses to read that as 0%.
            "null" => {
                return Err(CallError::Service(format!(
                    "AI detection is off (AI_DETECTION_DRIVER={}). Set a detector to score the text.",
                    self.name
                )));
            }
            "gptzero" => json!({"document": text}),
            "phrasly" => json!({"text": text}),
            other => return Err(CallError::Service(format!("AI detection driver {other} is not supported by the writer runner."))),
        };
        if self.key.is_empty() {
            return Err(CallError::Service(format!("AI detection is set to {} but its API key is missing.", self.name)));
        }
        // HttpDetector::http(): retry(2, 1000), so two tries in all.
        let res = send_with_retry(&self.name, 2, self.retry_base, usage, || {
            self.http.post(&self.url).header("x-api-key", &self.key).header("accept", "application/json").timeout(self.timeout).json(&body)
        })
        .await?;
        if !res.status().is_success() {
            let status = res.status().as_u16();
            return Err(CallError::Service(format!("{} answered HTTP {status}: {}", self.name, error_body(res).await)));
        }
        let body: Value = res.json().await.unwrap_or(Value::Null);
        match self.name.as_str() {
            "gptzero" => gptzero(&body),
            _ => phrasly(&body),
        }
    }
}

fn missing(name: &str, field: &str) -> CallError {
    CallError::Service(format!("{name} answered without {field}."))
}

/// `AiDetectionResult::fromClasses`: PHP round() is half away from zero, as Rust's.
fn gptzero(body: &Value) -> CallResult<Detection> {
    let doc = &body["documents"][0];
    let classes = &doc["class_probabilities"];
    if !classes.is_object() || as_float(&classes["human"]).is_none() || !numeric(&classes["human"]) {
        return Err(missing("gptzero", "documents.0.class_probabilities"));
    }
    let verdict = doc["predicted_class"].as_str().filter(|v| ["human", "mixed", "ai"].contains(v));
    let Some(verdict) = verdict else {
        return Err(missing("gptzero", "documents.0.predicted_class"));
    };
    let pct = |k: &str| -> i64 { (as_float(&classes[k]).unwrap_or(0.0) * 100.0).round().clamp(0.0, 100.0) as i64 };
    let mut c = Map::new();
    c.insert("ai".into(), json!(pct("ai")));
    c.insert("mixed".into(), json!(pct("mixed")));
    c.insert("human".into(), json!(pct("human")));
    let human = pct("human");
    c.insert("verdict".into(), json!(verdict));
    Ok(Detection { score: 100 - human, classes: Some(Value::Object(c)) })
}

/// `AiDetectionResult::fromProbability`: ceil, clamped to 0–100.
fn phrasly(body: &Value) -> CallResult<Detection> {
    let data = &body["data"];
    let share = &data["AIShare"];
    let percent = if numeric(share) { share } else { &data["AI"] };
    if !numeric(percent) {
        return Err(missing("phrasly", "data.AI"));
    }
    let p = as_float(percent).unwrap_or(0.0) / 100.0;
    Ok(Detection { score: (p * 100.0).ceil().clamp(0.0, 100.0) as i64, classes: None })
}

/// PHP `is_numeric`: a number, or a string that is one.
fn numeric(v: &Value) -> bool {
    match v {
        Value::Number(_) => true,
        Value::String(s) => s.trim_start().parse::<f64>().is_ok() && !s.ends_with(char::is_whitespace),
        _ => false,
    }
}

/// `AiDetectionResult::passes`: a verdict wins over the score.
pub fn passes(verdict: Option<&str>, score: Option<i64>, max_score: i64) -> bool {
    match verdict {
        Some(v) => v == "human",
        None => score.is_some_and(|s| s <= max_score),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gptzero_scores_one_minus_human() {
        let d = gptzero(&json!({"documents": [{"class_probabilities": {"ai": 0.125, "mixed": 0.1, "human": 0.775}, "predicted_class": "human"}]})).unwrap();
        assert_eq!(d.score, 22);
        assert_eq!(d.classes, Some(json!({"ai": 13, "mixed": 10, "human": 78, "verdict": "human"})));
    }

    #[test]
    fn phrasly_prefers_ai_share_and_rounds_up() {
        assert_eq!(phrasly(&json!({"data": {"AIShare": 12.1, "AI": 90}})).unwrap().score, 13);
        assert_eq!(phrasly(&json!({"data": {"AI": "40"}})).unwrap().score, 40);
        assert!(phrasly(&json!({"data": {}})).is_err());
    }
}
