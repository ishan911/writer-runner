//! Redis: the command queue from Laravel, the heartbeat, and the two shared
//! JSON keys (LiveBuffer, ResultCache) PHP reads through its `writer-json`
//! cache store (bsfg spec/writer-runner.md, "Contract").
//!
//! Every key carries the connection prefix PHP's client adds
//! (`database.redis.options.prefix`); the cache store's own prefix is empty.

use crate::config::Config;
use anyhow::Result;
use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct Redis {
    pub conn: ConnectionManager,
    prefix: String,
    cmd_key: String,
    processing_key: String,
    heartbeat_key: String,
    live_ttl: u64,
    live_throttle: Duration,
    result_ttl: u64,
}

/// One command from `RunnerQueue::push` / `control` (format v1).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Command {
    pub v: i64,
    pub op: String,
    #[serde(default)]
    pub draft_id: Option<i64>,
    #[serde(default)]
    pub stage: Option<i64>,
    #[serde(default)]
    pub fresh: bool,
    #[serde(default)]
    pub run_id: Option<i64>,
    #[serde(default)]
    pub queued_at: Option<String>,
    /// write_tag: the tag_texts row, its run token and the step to start at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag_text_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}

impl Redis {
    pub async fn connect(cfg: &Config) -> Result<Self> {
        Self::open(cfg, false).await
    }

    /// The connection the queue loop blocks on: no reply timeout, since a
    /// BRPOPLPUSH waits seconds by design (the client's default is 500 ms).
    pub async fn connect_blocking(cfg: &Config) -> Result<Self> {
        Self::open(cfg, true).await
    }

    async fn open(cfg: &Config, blocking: bool) -> Result<Self> {
        let client = redis::Client::open(cfg.redis_url())?;
        let mut mc = redis::aio::ConnectionManagerConfig::new();
        if blocking {
            mc = mc.set_response_timeout(None);
        }
        let conn = ConnectionManager::new_with_config(client, mc).await?;
        Ok(Self {
            conn,
            prefix: cfg.str("redis.prefix").unwrap_or("").to_string(),
            cmd_key: cfg.runner_key("commands"),
            processing_key: cfg.runner_key("processing"),
            heartbeat_key: cfg.runner_key("heartbeat"),
            live_ttl: cfg.int("description_writer.live.ttl", 600).max(1) as u64,
            live_throttle: Duration::from_millis(cfg.int("description_writer.live.throttle_ms", 500).max(0) as u64),
            result_ttl: cfg.int("description_writer.result_cache_days", 30).max(1) as u64 * 86_400,
        })
    }

    fn key(&self, k: &str) -> String {
        format!("{}{}", self.prefix, k)
    }

    // ---- commands ----------------------------------------------------------

    /// The next command, moved atomically to the processing list so a crash
    /// between here and `ack` loses nothing. None after `wait` with none.
    /// A raw string that is not a command is acknowledged and dropped.
    pub async fn next_command(&self, wait: Duration) -> Result<Option<(String, Option<Command>)>> {
        let mut c = self.conn.clone();
        // BRPOPLPUSH, not BLMOVE: the server runs Redis 5.0.3 (BLMOVE is 6.2+).
        // Same move: off the right of the queue, onto the left of processing.
        // Its timeout is whole seconds on Redis 5.
        let raw: Option<String> = redis::cmd("BRPOPLPUSH")
            .arg(&self.cmd_key)
            .arg(&self.processing_key)
            .arg(wait.as_secs().max(1))
            .query_async(&mut c)
            .await?;
        Ok(raw.map(|r| {
            let cmd = serde_json::from_str::<Command>(&r).ok();
            (r, cmd)
        }))
    }

    pub async fn ack(&self, raw: &str) -> Result<()> {
        let mut c = self.conn.clone();
        let _: i64 = c.lrem(&self.processing_key, 1, raw).await?;
        Ok(())
    }

    /// Commands a previous process took and never acknowledged, oldest
    /// first, removed from the processing list. One process per site, so
    /// nothing else touches the list meanwhile. Deleted before the caller
    /// pushes them back: a crash in between loses a command (the draft stays
    /// Running until PHP's stuck reset), never runs a paid stage twice.
    pub async fn take_orphans(&self) -> Result<Vec<String>> {
        let mut c = self.conn.clone();
        let mut all: Vec<String> = c.lrange(&self.processing_key, 0, -1).await?;
        let _: i64 = c.del(&self.processing_key).await?;
        // BRPOPLPUSH puts the newest at the left.
        all.reverse();
        Ok(all)
    }

    /// Puts a command at the consuming end, so it runs next.
    pub async fn push_front(&self, raw: &str) -> Result<()> {
        let mut c = self.conn.clone();
        let _: i64 = c.rpush(&self.cmd_key, raw).await?;
        Ok(())
    }

    pub async fn queued(&self) -> Result<i64> {
        let mut c = self.conn.clone();
        Ok(c.llen(&self.cmd_key).await?)
    }

    /// `{at, version, in_flight, queued, pid}`, 30 s TTL, read by
    /// `RunnerQueue::heartbeat()`.
    pub async fn heartbeat(&self, in_flight: usize) -> Result<()> {
        let queued = self.queued().await.unwrap_or(0);
        let v = json!({
            "at": crate::db::now_iso(),
            "version": env!("CARGO_PKG_VERSION"),
            "in_flight": in_flight,
            "queued": queued,
            "pid": std::process::id(),
        });
        let mut c = self.conn.clone();
        let _: () = c.set_ex(&self.heartbeat_key, v.to_string(), 30).await?;
        Ok(())
    }

    // ---- ResultCache ---------------------------------------------------------

    /// `ResultCache::key`.
    pub fn result_key(kind: &str, text: &str) -> String {
        use sha2::{Digest, Sha256};
        format!("dw:result:{kind}:{}", hex::encode(Sha256::digest(text.as_bytes())))
    }

    /// A cached answer, or None (a Redis error reads as a miss, as in PHP).
    pub async fn result_get(&self, kind: &str, text: &str) -> Option<Value> {
        let mut c = self.conn.clone();
        let raw: Option<String> = c.get(self.key(&Self::result_key(kind, text))).await.ok().flatten();
        raw.and_then(|r| serde_json::from_str::<Value>(&r).ok()).filter(|v| !v.is_null())
    }

    pub async fn result_put(&self, kind: &str, text: &str, value: &Value) {
        let mut c = self.conn.clone();
        // JSON_UNESCAPED_UNICODE | JSON_UNESCAPED_SLASHES, as JsonRedisStore.
        let body = serde_json::to_string(value).unwrap_or_default();
        let r: redis::RedisResult<()> = c.set_ex(self.key(&Self::result_key(kind, text)), body, self.result_ttl).await;
        if let Err(e) = r {
            tracing::warn!(kind, error = %e, "result cache write failed");
        }
    }

    pub fn live(&self, draft_id: i64, stage: i64) -> LiveBuffer {
        LiveBuffer { redis: self.clone(), draft_id, stage, pending: None }
    }
}

/// `Support\LiveBuffer`, write side, for one stage of one draft. Throttled
/// like PHP's: the first text is written at once, later ones at most every
/// throttle_ms; a log line or `flush` carries the latest along.
pub struct LiveBuffer {
    redis: Redis,
    draft_id: i64,
    stage: i64,
    pending: Option<Pending>,
}

struct Pending {
    text: String,
    written: Option<Instant>,
    dirty: bool,
}

impl LiveBuffer {
    fn key(&self) -> String {
        self.redis.key(&format!("dw:live:{}:{}", self.draft_id, self.stage))
    }

    pub async fn put(&mut self, text: &str) {
        let last = self.pending.as_ref().and_then(|p| p.written);
        let due = last.is_none_or(|l| l.elapsed() >= self.redis.live_throttle);
        self.pending = Some(Pending { text: text.to_string(), written: last, dirty: true });
        if due {
            let t = text.to_string();
            self.write(move |v| {
                v["text"] = Value::String(t);
            })
            .await;
            self.pending = Some(Pending { text: text.to_string(), written: Some(Instant::now()), dirty: false });
        }
    }

    pub async fn log(&mut self, line: &str) {
        let carry = self.pending.as_ref().filter(|p| p.dirty).map(|p| p.text.clone());
        let entry = json!({"at": crate::db::now_iso(), "line": crate::php::mb_prefix(line, 300)});
        self.write(move |v| {
            if !v["log"].is_array() {
                v["log"] = json!([]);
            }
            v["log"].as_array_mut().unwrap().push(entry);
            if let Some(t) = carry {
                v["text"] = Value::String(t);
            }
        })
        .await;
        if let Some(p) = self.pending.as_mut() {
            p.dirty = false;
        }
    }

    pub async fn flush(&mut self) {
        if let Some(t) = self.pending.as_ref().filter(|p| p.dirty).map(|p| p.text.clone()) {
            let t2 = t.clone();
            self.write(move |v| {
                v["text"] = Value::String(t2);
            })
            .await;
            self.pending = Some(Pending { text: t, written: Some(Instant::now()), dirty: false });
        }
    }

    /// Read, change, write with the TTL. A Redis failure is logged, never
    /// raised: the live view is a convenience, the stage's result is not.
    async fn write(&self, change: impl FnOnce(&mut Value)) {
        let key = self.key();
        let mut c = self.redis.conn.clone();
        let current: Option<String> = match c.get(&key).await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "live buffer read failed");
                return;
            }
        };
        let mut v = current
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({"stage": self.stage, "text": "", "log": []}));
        change(&mut v);
        v["at"] = Value::String(crate::db::now_iso());
        let r: redis::RedisResult<()> = c.set_ex(&key, v.to_string(), self.redis.live_ttl).await;
        if let Err(e) = r {
            tracing::warn!(error = %e, "live buffer write failed");
        }
    }
}

/// `LiveBuffer::partialJsonString`: the value of `field` in a JSON object
/// that is still arriving, decoded as far as it goes.
pub fn partial_json_string(json: &str, field: &str) -> String {
    let re = regex::Regex::new(&format!(r#""{}"\s*:\s*""#, regex::escape(field))).unwrap();
    let Some(m) = re.find(json) else { return String::new() };
    let b = json.as_bytes();
    let n = b.len();
    let mut i = m.end();
    let mut raw: Vec<u8> = vec![];
    while i < n {
        let c = b[i];
        if c == b'"' {
            break;
        }
        if c == b'\\' {
            if i + 1 >= n {
                break;
            }
            if b[i + 1] == b'u' {
                if i + 6 > n {
                    break;
                }
                raw.extend_from_slice(&b[i..i + 6]);
                i += 6;
                continue;
            }
            raw.extend_from_slice(&b[i..i + 2]);
            i += 2;
            continue;
        }
        raw.push(c);
        i += 1;
    }
    let mut raw = String::from_utf8_lossy(&raw).into_owned();
    // A lone high surrogate (its low half not here yet) does not decode.
    let lone = regex::Regex::new(r"\\u[dD][89abAB][0-9a-fA-F]{2}$").unwrap();
    raw = lone.replace(&raw, "").into_owned();
    serde_json::from_str::<String>(&format!("\"{raw}\"")).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_json_reads_what_has_arrived() {
        assert_eq!(partial_json_string(r#"{"description": "Hello \"wor"#, "description"), "Hello \"wor");
        assert_eq!(partial_json_string(r#"{"description": "a\nb\"#, "description"), "a\nb");
        assert_eq!(partial_json_string(r#"{"description": "caf\u00e9 \ud83d"#, "description"), "café ");
        assert_eq!(partial_json_string(r#"{"tags": []}"#, "description"), "");
        assert_eq!(partial_json_string(r#"{"description": "done", "tags": []}"#, "description"), "done");
    }

    #[test]
    fn result_key_matches_php() {
        // php -r 'echo "dw:result:humanize:phrasly:balanced:".hash("sha256", "abc");'
        assert_eq!(
            Redis::result_key("humanize:phrasly:balanced", "abc"),
            "dw:result:humanize:phrasly:balanced:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn a_command_parses() {
        let c: Command = serde_json::from_str(r#"{"v":1,"op":"run_stage","draft_id":123,"stage":0,"fresh":false,"run_id":null,"queued_at":"x"}"#).unwrap();
        assert_eq!((c.op.as_str(), c.draft_id, c.stage, c.run_id), ("run_stage", Some(123), Some(0), None));
    }
}
