//! Port of `Services\OpenAiClient`: chat (plain and streamed) and research
//! (Responses API with web_search, streamed).
//!
//! The messages it raises are the PHP ones word for word: they land in the
//! draft's `error` column and the Activity log, where Danny reads them.

use super::{CallError, CallResult, SseLines, StageUsage, error_body, send_with_retry};
use crate::config::{Config, as_int};
use futures::StreamExt;
use reqwest::{Client, Response};
use serde_json::{Map, Value, json};
use std::time::Duration;

#[derive(Clone)]
pub struct OpenAi {
    http: Client,
    base_url: String,
    key: String,
    timeout: Duration,
    research_timeout: Duration,
    temperature: Option<Value>,
    /// 1.5 s in PHP (`retry(3, 1500)`); tests shorten it.
    pub retry_base: Duration,
}

/// What one chat call asks for (`$options` in PHP).
#[derive(Clone, Debug, Default)]
pub struct ChatOptions {
    pub model: String,
    pub json: bool,
    /// '' or 'none' leaves the field out (models that reject it answer 400).
    pub reasoning_effort: String,
}

impl OpenAi {
    pub fn new(http: Client, cfg: &Config) -> Self {
        let timeout = cfg.int("description_writer.openai.timeout", 120).max(1) as u64;
        let research = as_int(cfg.get("description_writer.openai.research_timeout")).unwrap_or(timeout as i64).max(1) as u64;
        let temperature = match cfg.get("description_writer.openai.temperature") {
            Value::Null => None,
            v => Some(v.clone()),
        };
        Self {
            http,
            base_url: cfg.str("description_writer.openai.base_url").unwrap_or("https://api.openai.com/v1").trim_end_matches('/').to_string(),
            key: cfg.str("description_writer.openai.key").unwrap_or("").to_string(),
            timeout: Duration::from_secs(timeout),
            research_timeout: Duration::from_secs(research),
            temperature,
            retry_base: Duration::from_millis(1500),
        }
    }

    fn check_key(&self) -> CallResult<()> {
        if self.key.is_empty() {
            return Err(CallError::Service("OPENAI_API_KEY is not set.".into()));
        }
        Ok(())
    }

    fn payload(&self, system: &str, user: &str, o: &ChatOptions) -> Map<String, Value> {
        let mut p = Map::new();
        p.insert("model".into(), json!(o.model));
        p.insert("messages".into(), json!([{"role": "system", "content": system}, {"role": "user", "content": user}]));
        if o.json {
            p.insert("response_format".into(), json!({"type": "json_object"}));
        }
        if let Some(t) = &self.temperature {
            p.insert("temperature".into(), t.clone());
        }
        if !o.reasoning_effort.is_empty() && o.reasoning_effort != "none" {
            p.insert("reasoning_effort".into(), json!(o.reasoning_effort));
        }
        p
    }

    async fn post(&self, path: &str, body: &Value, timeout: Duration, usage: &StageUsage) -> CallResult<Response> {
        let url = format!("{}{}", self.base_url, path);
        send_with_retry("OpenAI", 3, self.retry_base, usage, || {
            self.http.post(&url).bearer_auth(&self.key).timeout(timeout).json(body)
        })
        .await
    }

    /// `chat()`: one plain call.
    pub async fn chat(&self, system: &str, user: &str, o: &ChatOptions, usage: &StageUsage) -> CallResult<String> {
        self.check_key()?;
        let res = self.post("/chat/completions", &Value::Object(self.payload(system, user, o)), self.timeout, usage).await?;
        if !res.status().is_success() {
            let status = res.status().as_u16();
            let body: Value = res.json().await.unwrap_or(Value::Null);
            let msg = body["error"]["message"].as_str().unwrap_or("unknown");
            return Err(CallError::Service(format!("OpenAI error {status}: {msg}")));
        }
        let data: Value = res.json().await.map_err(|e| CallError::Service(format!("OpenAI stream broke: {e}")))?;
        completion_text(&data, usage)
    }

    /// `json()`: a chat call in JSON mode, decoded.
    pub async fn json(&self, system: &str, user: &str, o: &ChatOptions, usage: &StageUsage) -> CallResult<Map<String, Value>> {
        let o = ChatOptions { json: true, ..o.clone() };
        let raw = self.chat(system, user, &o, usage).await?;
        match serde_json::from_str::<Value>(&raw) {
            Ok(Value::Object(m)) => Ok(m),
            // PHP's is_array() also takes a JSON list; nothing in the prompts asks for one.
            Ok(Value::Array(a)) => Ok(a.into_iter().enumerate().map(|(i, v)| (i.to_string(), v)).collect()),
            _ => Err(CallError::Service("OpenAI did not return valid JSON.".into())),
        }
    }

    /// `chatStream()`: `on_text` gets the whole answer so far after each delta.
    pub async fn chat_stream(
        &self,
        system: &str,
        user: &str,
        o: &ChatOptions,
        usage: &StageUsage,
        mut on_text: impl FnMut(&str),
    ) -> CallResult<String> {
        self.check_key()?;
        let mut payload = self.payload(system, user, o);
        payload.insert("stream".into(), json!(true));
        payload.insert("stream_options".into(), json!({"include_usage": true}));
        let res = self.post("/chat/completions", &Value::Object(payload), self.timeout, usage).await?;
        if !res.status().is_success() {
            let status = res.status().as_u16();
            if status == 400 || status == 404 {
                tracing::info!("OpenAI stream refused ({status}), one plain call instead");
                return Box::pin(self.chat(system, user, o, usage)).await;
            }
            return Err(CallError::Service(format!("OpenAI error {status}: {}", error_message(res).await)));
        }
        if !is_event_stream(&res) {
            let data: Value = res.json().await.unwrap_or(Value::Null);
            return completion_text(&data, usage);
        }

        let mut text = String::new();
        let mut refusal = String::new();
        let mut finish: Option<String> = None;
        let mut done = false;
        let mut last_usage: Option<Value> = None;
        let mut sse = SseLines::default();
        let mut body = res.bytes_stream();
        let mut handle = |data: String, text: &mut String| -> bool {
            if data == "[DONE]" {
                return true;
            }
            let Ok(chunk) = serde_json::from_str::<Value>(&data) else { return false };
            if chunk["usage"].is_object() {
                last_usage = Some(chunk["usage"].clone());
            }
            let choice = &chunk["choices"][0];
            if !choice.is_object() {
                return false;
            }
            if let Some(f) = choice["finish_reason"].as_str() {
                finish = Some(f.to_string());
            }
            refusal.push_str(choice["delta"]["refusal"].as_str().unwrap_or(""));
            if let Some(delta) = choice["delta"]["content"].as_str().filter(|d| !d.is_empty()) {
                text.push_str(delta);
                on_text(text);
            }
            false
        };
        'read: loop {
            match body.next().await {
                Some(Ok(bytes)) => {
                    for data in sse.push(&bytes) {
                        if handle(data, &mut text) {
                            done = true;
                            break 'read;
                        }
                    }
                }
                Some(Err(e)) => {
                    add_chat_usage(last_usage.as_ref(), usage);
                    return Err(CallError::Service(format!("OpenAI stream broke: {e}")));
                }
                None => {
                    if let Some(data) = sse.finish() {
                        done = handle(data, &mut text);
                    }
                    break;
                }
            }
        }
        // Before the refusal check: a refused call is billed too.
        add_chat_usage(last_usage.as_ref(), usage);
        if finish.as_deref() == Some("content_filter") || !refusal.is_empty() {
            return Err(CallError::Refused(if refusal.is_empty() { "The AI provider refused this request.".into() } else { refusal }));
        }
        if !done && finish.is_none() {
            return Err(CallError::Service("OpenAI stream ended before the answer was complete.".into()));
        }
        let text = crate::php::trim(&text).to_string();
        if text.is_empty() {
            return Err(CallError::Service("OpenAI returned an empty answer.".into()));
        }
        Ok(text)
    }

    /// `research_once`, tried again when OpenAI cut it off for the tokens used
    /// that minute. An exception to "a broken stream is never retried": this one
    /// has a known cause and a known cure, and going on without research pays for
    /// a text of ten words. What was used before the cut is counted, and billed.
    pub async fn research(&self, model: &str, system: &str, user: &str, usage: &StageUsage, mut on_log: impl FnMut(&str)) -> CallResult<Map<String, Value>> {
        for n in 1..3 {
            match self.research_once(model, system, user, usage, &mut on_log).await {
                Err(CallError::Service(e)) if e.contains(RATE_LIMITED) => {
                    usage.rate_limited.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    // The limit is per minute, and those cut off together must
                    // not come back together: 20 to 30 s, then 40 to 50 s.
                    let wait = self.retry_base * 14 * n + self.retry_base.mul_f64(rand::random::<f64>() * 6.0);
                    tracing::warn!(n, wait_ms = wait.as_millis() as u64, error = %e, "research cut off by the token limit, trying again");
                    tokio::time::sleep(wait).await;
                }
                other => return other,
            }
        }
        self.research_once(model, system, user, usage, &mut on_log).await
    }

    /// `research()`: `on_log` gets "Searching: …" / "Reading: …", each once.
    async fn research_once(&self, model: &str, system: &str, user: &str, usage: &StageUsage, mut on_log: impl FnMut(&str)) -> CallResult<Map<String, Value>> {
        self.check_key()?;
        let payload = json!({"model": model, "instructions": system, "input": user, "tools": [{"type": "web_search"}]});
        let mut streamed = payload.clone();
        streamed["stream"] = json!(true);
        let res = self.post("/responses", &streamed, self.research_timeout, usage).await?;
        if !res.status().is_success() {
            let status = res.status().as_u16();
            if status != 400 && status != 404 {
                return Err(CallError::Service(format!("OpenAI error {status}: {}", error_message(res).await)));
            }
            tracing::info!("OpenAI research stream refused ({status}), one plain call instead");
            let res = self.post("/responses", &payload, self.research_timeout, usage).await?;
            if !res.status().is_success() {
                let status = res.status().as_u16();
                let body: Value = res.json().await.unwrap_or(Value::Null);
                return Err(CallError::Service(format!("OpenAI error {status}: {}", body["error"]["message"].as_str().unwrap_or("unknown"))));
            }
            let data: Value = res.json().await.unwrap_or(Value::Null);
            return research_answer(&data, usage);
        }
        if !is_event_stream(&res) {
            let data: Value = res.json().await.unwrap_or(Value::Null);
            return research_answer(&data, usage);
        }

        let mut seen: Vec<String> = vec![];
        let mut completed: Option<Value> = None;
        let mut sse = SseLines::default();
        let mut body = res.bytes_stream();
        let mut handle = |data: String| -> CallResult<Option<Value>> {
            let Ok(event) = serde_json::from_str::<Value>(&data) else { return Ok(None) };
            let kind = event["type"].as_str().unwrap_or("");
            if matches!(kind, "response.output_item.added" | "response.output_item.done") && event["item"]["type"] == "web_search_call" {
                let action = &event["item"]["action"];
                let line = match action["type"].as_str() {
                    Some("search") => action["query"].as_str().map(|q| format!("Searching: {q}")),
                    Some("open_page") => action["url"].as_str().map(|u| format!("Reading: {u}")),
                    _ => None,
                };
                if let Some(line) = line.filter(|l| !seen.contains(l)) {
                    on_log(&line);
                    seen.push(line);
                }
            }
            if kind == "response.completed" {
                return Ok(Some(event["response"].clone()));
            }
            if matches!(kind, "response.failed" | "response.incomplete" | "error") {
                add_research_usage(&event["response"]["usage"], usage);
                return Err(CallError::Service(format!("OpenAI research failed: {}", stream_error(&event).unwrap_or_else(|| kind.to_string()))));
            }
            Ok(None)
        };
        'read: loop {
            match body.next().await {
                Some(Ok(bytes)) => {
                    for data in sse.push(&bytes) {
                        if let Some(r) = handle(data)? {
                            completed = Some(r);
                            break 'read;
                        }
                    }
                }
                Some(Err(e)) => return Err(CallError::Service(format!("OpenAI research stream broke: {e}"))),
                None => {
                    if let Some(data) = sse.finish() {
                        completed = handle(data)?;
                    }
                    break;
                }
            }
        }
        match completed {
            Some(r) => research_answer(&r, usage),
            None => Err(CallError::Service("OpenAI research stream ended before the answer was complete.".into())),
        }
    }
}

fn is_event_stream(res: &Response) -> bool {
    res.headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().contains("text/event-stream"))
}

async fn error_message(res: Response) -> String {
    let body = error_body(res).await;
    serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
        .unwrap_or_else(|| "unknown".into())
}

fn add_chat_usage(u: Option<&Value>, usage: &StageUsage) {
    if let Some(u) = u.filter(|u| u.is_object()) {
        usage.add(
            as_int(&u["prompt_tokens"]).unwrap_or(0),
            as_int(&u["prompt_tokens_details"]["cached_tokens"]).unwrap_or(0),
            as_int(&u["completion_tokens"]).unwrap_or(0),
        );
    }
}

fn add_research_usage(u: &Value, usage: &StageUsage) {
    if u.is_object() {
        usage.add(
            as_int(&u["input_tokens"]).unwrap_or(0),
            as_int(&u["input_tokens_details"]["cached_tokens"]).unwrap_or(0),
            as_int(&u["output_tokens"]).unwrap_or(0),
        );
    }
}

fn completion_text(data: &Value, usage: &StageUsage) -> CallResult<String> {
    add_chat_usage(Some(&data["usage"]), usage);
    let choice = &data["choices"][0];
    let refusal = &choice["message"]["refusal"];
    if choice["finish_reason"] == "content_filter" || crate::config::truthy(refusal) {
        return Err(CallError::Refused(refusal.as_str().unwrap_or("The AI provider refused this request.").to_string()));
    }
    let text = crate::php::trim(choice["message"]["content"].as_str().unwrap_or("")).to_string();
    if text.is_empty() {
        return Err(CallError::Service("OpenAI returned an empty answer.".into()));
    }
    Ok(text)
}

/// No JSON mode alongside web_search, so the outermost `{…}` of the text.
/// OpenAI's code for it, as `stream_error` puts it in the message.
const RATE_LIMITED: &str = "OpenAI research failed: rate_limit_exceeded";

/// The reason in a stream's failure event, code first. It sits in the response,
/// in `error`, or on the event itself, depending on the event.
fn stream_error(event: &Value) -> Option<String> {
    let at = [&event["response"]["error"], &event["error"], event].into_iter().find(|e| e["message"].is_string() || e["code"].is_string());
    let part = |k: &str| at.and_then(|e| e[k].as_str()).filter(|s| !s.is_empty());
    match (part("code"), part("message")) {
        (Some(c), Some(m)) => Some(format!("{c}: {m}")),
        (one, other) => one.or(other).or(event["response"]["incomplete_details"]["reason"].as_str()).map(str::to_string),
    }
}

fn research_answer(response: &Value, usage: &StageUsage) -> CallResult<Map<String, Value>> {
    add_research_usage(&response["usage"], usage);
    let mut text = String::new();
    for item in response["output"].as_array().into_iter().flatten() {
        for part in item["content"].as_array().into_iter().flatten() {
            match part["type"].as_str() {
                Some("refusal") => {
                    return Err(CallError::Refused(part["refusal"].as_str().unwrap_or("The AI provider refused this request.").to_string()));
                }
                Some("output_text") => text.push_str(part["text"].as_str().unwrap_or("")),
                _ => {}
            }
        }
    }
    let parsed = match (text.find('{'), text.rfind('}')) {
        (Some(s), Some(e)) if e > s => serde_json::from_str::<Value>(&text[s..=e]).ok(),
        _ => None,
    };
    match parsed {
        Some(Value::Object(m)) => Ok(m),
        _ => Err(CallError::Service("The research step did not return valid JSON.".into())),
    }
}

#[cfg(test)]
mod stream_error_tests {
    use super::*;

    #[test]
    fn a_failed_stream_says_why() {
        for (event, why) in [
            (json!({"type": "error", "error": {"type": "tokens", "code": "rate_limit_exceeded", "message": "Slow down"}}), Some("rate_limit_exceeded: Slow down")),
            (json!({"type": "error", "code": "server_error", "message": "Oops"}), Some("server_error: Oops")),
            (json!({"type": "response.failed", "response": {"error": {"code": null, "message": "Bad"}}}), Some("Bad")),
            (json!({"type": "response.incomplete", "response": {"error": null, "incomplete_details": {"reason": "max_output_tokens"}}}), Some("max_output_tokens")),
            (json!({"type": "error"}), None),
        ] {
            assert_eq!(stream_error(&event).as_deref(), why);
        }
    }
}
