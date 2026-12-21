//! Calls to the site itself, for what only Laravel may decide (bsfg
//! spec/writer-runner.md, "The page's API"). Signed for the admin who is
//! logged in here; Laravel checks the signature and the role on every call.

use crate::config::Config;
use anyhow::{Context, Result};
use hmac::{Hmac, KeyInit, Mac};
use reqwest::{Client, Method};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::time::Duration;

pub struct Laravel {
    http: Client,
    base: String,
    secret: String,
    /// "user:password" of a site behind HTTP basic auth (dev).
    basic_auth: Option<String>,
}

/// Laravel said no, in a sentence for the person who clicked (422).
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Refused(pub String);

/// `RunnerSignature::sign`.
pub fn sign(secret: &str, uid: i64, time: i64, method: &str, path: &str, body: &str) -> String {
    let line = ["api", &time.to_string(), &uid.to_string(), method, path, &hex::encode(Sha256::digest(body))].join("\n");
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC takes any key length");
    mac.update(line.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

impl Laravel {
    pub fn new(http: Client, cfg: &Config) -> Self {
        Self {
            http,
            base: cfg.str("app.url").unwrap_or("").trim_end_matches('/').to_string(),
            secret: cfg.str("description_writer.runner.secret").unwrap_or("").to_string(),
            basic_auth: cfg.str("description_writer.runner.api_basic_auth").map(str::to_string),
        }
    }

    pub async fn get(&self, uid: i64, path: &str) -> Result<Value> {
        self.call(uid, Method::GET, path, String::new()).await
    }

    /// `uid` 0 is the runner itself, for its own follow-ups. Laravel takes a
    /// signature once, so every body carries a random value: two real clicks
    /// in one second must not look like a repeated call.
    pub async fn post(&self, uid: i64, path: &str, mut body: Value) -> Result<Value> {
        body["nonce"] = format!("{:032x}", rand::random::<u128>()).into();
        self.call(uid, Method::POST, path, body.to_string()).await
    }

    async fn call(&self, uid: i64, method: Method, path: &str, body: String) -> Result<Value> {
        let time = chrono::Utc::now().timestamp();
        let mut req = self
            .http
            .request(method.clone(), format!("{}{path}", self.base))
            // Starting 50 games is a few seconds of work there.
            .timeout(Duration::from_secs(if method == Method::GET { 10 } else { 60 }))
            .header("accept", "application/json")
            .header("x-writer-user", uid)
            .header("x-writer-time", time)
            .header("x-writer-signature", sign(&self.secret, uid, time, method.as_str(), path, &body));
        if let Some((user, password)) = self.basic_auth.as_deref().and_then(|a| a.split_once(':')) {
            req = req.basic_auth(user, Some(password));
        }
        if !body.is_empty() {
            req = req.header("content-type", "application/json").body(body);
        }
        let res = req.send().await.with_context(|| format!("calling {path}"))?;
        let status = res.status();
        if status == 422 {
            let body: Value = res.json().await.unwrap_or_default();
            anyhow::bail!(Refused(body["message"].as_str().unwrap_or("That did not work.").to_string()));
        }
        anyhow::ensure!(status.is_success(), "{path} answered {status}");
        res.json().await.with_context(|| format!("{path} did not answer JSON"))
    }
}
