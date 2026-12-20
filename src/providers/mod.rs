//! The paid HTTP calls: OpenAI, Phrasly's humanizer, the site's AI detector.
//!
//! One retry rule for all of them (bsfg spec/writer-runner.md, "Retry rule"):
//! retry only what the provider never ran (a refused connection, 429, 5xx),
//! honouring `retry-after`, and never a timeout or a broken stream, which the
//! provider finishes and bills whatever we do. A stage itself runs once.

pub mod detector;
pub mod openai;
pub mod phrasly;

use rand::RngExt;
use reqwest::{RequestBuilder, Response, StatusCode};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

/// What a stage's provider calls report back: errors, and the counters the
/// run item and the Activity entry need.
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    /// The provider refused the content (policy). Retrying will not help.
    #[error("{0}")]
    Refused(String),
    #[error("{0}")]
    Service(String),
}

pub type CallResult<T> = Result<T, CallError>;

/// OpenAI tokens one stage used, for its done / failed Activity entry.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Tokens {
    pub prompt: i64,
    pub cached: i64,
    pub completion: i64,
}

/// Per-stage counters shared by the calls a stage makes (`Support\Usage`).
#[derive(Debug, Default)]
pub struct StageUsage {
    tokens: Mutex<Option<Tokens>>,
    /// 429 answers waited out, for writer_run_items.rate_limited.
    pub rate_limited: AtomicU32,
}

impl StageUsage {
    pub fn add(&self, prompt: i64, cached: i64, completion: i64) {
        let mut t = self.tokens.lock().unwrap();
        let cur = t.unwrap_or_default();
        *t = Some(Tokens { prompt: cur.prompt + prompt, cached: cur.cached + cached, completion: cur.completion + completion });
    }

    pub fn tokens(&self) -> Option<Tokens> {
        *self.tokens.lock().unwrap()
    }
}

/// How long to wait before attempt `n` (0-based): the provider's
/// `retry-after` when it gave one, else exponential from `base` with jitter,
/// capped at a minute.
fn backoff(n: u32, base: Duration, retry_after: Option<Duration>) -> Duration {
    if let Some(d) = retry_after {
        return d.min(Duration::from_secs(60));
    }
    let exp = base.saturating_mul(2u32.saturating_pow(n)).min(Duration::from_secs(60));
    let jitter = rand::rng().random_range(0..=exp.as_millis() as u64 / 4);
    exp + Duration::from_millis(jitter)
}

fn retry_after(res: &Response) -> Option<Duration> {
    let v = res.headers().get("retry-after")?.to_str().ok()?;
    v.trim().parse::<f64>().ok().map(Duration::from_secs_f64)
}

fn retryable_status(s: StatusCode) -> bool {
    matches!(s.as_u16(), 429 | 500 | 502 | 503 | 504)
}

/// Sends `build()` until it gets an answer worth keeping: a success, or a
/// failure that is not worth retrying (4xx but 429). Gives up after
/// `attempts` and returns the last answer, so the caller reports the
/// provider's own error. A timeout is returned at once, never retried.
pub async fn send_with_retry(
    name: &str,
    attempts: u32,
    base: Duration,
    usage: &StageUsage,
    build: impl Fn() -> RequestBuilder,
) -> CallResult<Response> {
    let tries = AtomicU32::new(0);
    loop {
        let n = tries.fetch_add(1, Ordering::Relaxed);
        let last = n + 1 >= attempts;
        match build().send().await {
            Ok(res) if !last && retryable_status(res.status()) => {
                let wait = backoff(n, base, retry_after(&res));
                if res.status() == StatusCode::TOO_MANY_REQUESTS {
                    usage.rate_limited.fetch_add(1, Ordering::Relaxed);
                }
                tracing::warn!(provider = name, status = %res.status(), wait_ms = wait.as_millis() as u64, "retrying");
                tokio::time::sleep(wait).await;
            }
            Ok(res) => return Ok(res),
            Err(e) if e.is_timeout() => {
                tracing::warn!(provider = name, "timed out, not retried (billed anyway)");
                return Err(CallError::Service(format!("{name} timed out: {e}")));
            }
            Err(e) if e.is_connect() && !last => {
                let wait = backoff(n, base, None);
                tracing::warn!(provider = name, error = %e, wait_ms = wait.as_millis() as u64, "connection failed, retrying");
                tokio::time::sleep(wait).await;
            }
            Err(e) => return Err(CallError::Service(format!("{name} request failed: {e}"))),
        }
    }
}

/// The `data:` payloads of a server-sent event stream, fed as chunks arrive.
#[derive(Default)]
pub struct SseLines {
    buf: String,
}

impl SseLines {
    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buf.push_str(&String::from_utf8_lossy(chunk));
        let mut out = vec![];
        while let Some(pos) = self.buf.find('\n') {
            let line: String = self.buf.drain(..=pos).collect();
            let line = line.trim_end_matches(['\n', '\r']);
            if let Some(data) = line.strip_prefix("data:") {
                out.push(data.trim().to_string());
            }
        }
        out
    }

    pub fn finish(&mut self) -> Option<String> {
        let line = std::mem::take(&mut self.buf);
        line.trim().strip_prefix("data:").map(|d| d.trim().to_string())
    }
}

/// The body of a failed answer, cut for an error message.
pub async fn error_body(res: Response) -> String {
    let body = res.text().await.unwrap_or_default();
    crate::php::mb_prefix(&body, 300)
}
