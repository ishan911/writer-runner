//! Calls to the site itself, for what only Laravel may decide (bsfg
//! spec/writer-runner.md, "The page's API"). Signed for the admin who is
//! logged in here; Laravel checks the signature and the role on every call.
//!
//! A connected site has other accounts, so a call to it names the person instead
//! of giving a number, and the home site is asked first whether they are still
//! an admin.

use crate::config::Config;
use crate::web::auth::User;
use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use reqwest::{Client, Method};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;

pub struct Laravel {
    http: Client,
    base: String,
    secret: String,
    /// "user:password" of a site behind HTTP basic auth (dev).
    basic_auth: Option<String>,
    /// Of a connected site: where the accounts are.
    home: Option<Arc<Laravel>>,
}

/// Laravel said no, in a sentence for the person who clicked (422).
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Refused(pub String);

fn hmac(secret: &str, purpose: &str, who: [&str; 2], method: &str, path: &str, body: &str) -> String {
    let line = [purpose, who[0], who[1], method, path, &hex::encode(Sha256::digest(body))].join("\n");
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC takes any key length");
    mac.update(line.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// `RunnerSignature::sign`.
pub fn sign(secret: &str, uid: i64, time: i64, method: &str, path: &str, body: &str) -> String {
    hmac(secret, "api", [&time.to_string(), &uid.to_string()], method, path, body)
}

/// The same for a connected site: the person's name, as the header has it.
pub fn sign_for_site(secret: &str, name: &str, time: i64, method: &str, path: &str, body: &str) -> String {
    hmac(secret, "site", [&time.to_string(), name], method, path, body)
}

/// Who a call is for.
enum Who<'a> {
    Admin(&'a User),
    /// This program itself, for its own follow-ups.
    Runner,
}

impl Laravel {
    pub fn new(http: Client, cfg: &Config) -> Self {
        Self {
            http,
            base: cfg.str("app.url").unwrap_or("").trim_end_matches('/').to_string(),
            secret: cfg.str("description_writer.runner.secret").unwrap_or("").to_string(),
            basic_auth: cfg.str("description_writer.runner.api_basic_auth").map(str::to_string),
            home: None,
        }
    }

    pub fn connected(http: Client, cfg: &Config, home: Arc<Laravel>) -> Self {
        Self { home: Some(home), ..Self::new(http, cfg) }
    }

    pub async fn get(&self, user: &User, path: &str) -> Result<Value> {
        self.may(user).await?;
        self.call(Who::Admin(user), Method::GET, path, String::new()).await
    }

    pub async fn post(&self, user: &User, path: &str, body: Value) -> Result<Value> {
        self.may(user).await?;
        self.send(Who::Admin(user), path, body).await
    }

    /// What this program does by itself.
    pub async fn report(&self, path: &str, body: Value) -> Result<Value> {
        self.send(Who::Runner, path, body).await
    }

    /// `GET /me` of the home site: whether this is still an admin, and its list of sites.
    pub async fn me(&self, user: &User) -> Result<Value> {
        self.home.as_deref().unwrap_or(self).call(Who::Admin(user), Method::GET, "/api/writer-page/me", String::new()).await
    }

    /// The home site checks the role on each call itself. A connected one cannot.
    pub async fn may(&self, user: &User) -> Result<()> {
        if self.home.is_some() {
            self.me(user).await?;
        }
        Ok(())
    }

    /// A signature is taken once, so every body carries a random value: two real
    /// clicks in one second must not look like a repeated call.
    async fn send(&self, who: Who<'_>, path: &str, mut body: Value) -> Result<Value> {
        body["nonce"] = format!("{:032x}", rand::random::<u128>()).into();
        self.call(who, Method::POST, path, body.to_string()).await
    }

    async fn call(&self, who: Who<'_>, method: Method, path: &str, body: String) -> Result<Value> {
        let time = chrono::Utc::now().timestamp();
        let (header, value, signature) = if self.home.is_some() {
            let name = match who {
                // No name means the runner, so a person always has one.
                Who::Admin(u) => URL_SAFE_NO_PAD.encode(if u.name.trim().is_empty() { "An admin" } else { u.name.trim() }),
                Who::Runner => String::new(),
            };
            let signature = sign_for_site(&self.secret, &name, time, method.as_str(), path, &body);
            ("x-writer-name", name, signature)
        } else {
            let uid = match who {
                Who::Admin(u) => u.uid,
                Who::Runner => 0,
            };
            ("x-writer-user", uid.to_string(), sign(&self.secret, uid, time, method.as_str(), path, &body))
        };
        let mut req = self
            .http
            .request(method.clone(), format!("{}{path}", self.base))
            // Starting 50 games is a few seconds of work there.
            .timeout(Duration::from_secs(if method == Method::GET { 10 } else { 60 }))
            .header("accept", "application/json")
            .header(header, value)
            .header("x-writer-time", time)
            .header("x-writer-signature", signature);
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
        if status == 403 && path.ends_with("/me") {
            anyhow::bail!(Refused("Only an admin can use the writer page.".into()));
        }
        anyhow::ensure!(status.is_success(), "{path} answered {status}");
        res.json().await.with_context(|| format!("{path} did not answer JSON"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same example is in jerkdolls (internal/core/writer/writer_test.go).
    #[test]
    fn signs_for_a_connected_site() {
        let name = URL_SAFE_NO_PAD.encode("Danny");
        assert_eq!(name, "RGFubnk");
        assert_eq!(
            sign_for_site(&"s".repeat(32), &name, 1_800_000_000, "POST", "/api/writer-page/runs", r#"{"count":2}"#),
            "22f6bd03aa3de726c16511ae83153696f8dfb0b5c0a99383f1c5abe16894eecb"
        );
    }
}
