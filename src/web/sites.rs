//! The sites this page writes for: the home site, where people log in and whose
//! keys are used, and those connected to it (bsfg spec/writer-runner.md,
//! "Connecting a site").

use super::batch;
use super::laravel::Laravel;
use crate::config::Config;
use crate::db::Pool;
use crate::pipeline::Ctx;
use axum::http::HeaderValue;
use serde_json::{Value, json};
use std::sync::{Arc, RwLock};

pub struct Site {
    /// Its name in the list and on every request: the host without www.
    pub name: String,
    pub cfg: Arc<Config>,
    pub db: Pool,
    pub laravel: Arc<Laravel>,
    /// What writes for it. The home site needs none here: its AI calls outside
    /// the queue are Laravel's own.
    pub ctx: Option<Arc<Ctx>>,
}

impl Site {
    pub fn home(cfg: Arc<Config>, db: Pool, laravel: Arc<Laravel>) -> Self {
        Self { name: cfg.host(), cfg, db, laravel, ctx: None }
    }

    pub fn connected(ctx: Arc<Ctx>) -> Self {
        Self { name: ctx.cfg.host(), cfg: ctx.cfg.clone(), db: ctx.db.clone(), laravel: ctx.laravel.clone(), ctx: Some(ctx) }
    }

    /// A part of the page this site has: "tags" (Tag footer text), "vote" (Vote games).
    pub fn has(&self, feature: &str) -> bool {
        !self.cfg.is_connected() || self.cfg.get("page.features").as_array().is_some_and(|f| f.iter().any(|v| v == feature))
    }

    pub fn url(&self) -> &str {
        self.cfg.str("app.url").unwrap_or("").trim_end_matches('/')
    }

    /// A page of its admin. Only http(s): it ends up in a link.
    pub fn link(&self, name: &str) -> Option<String> {
        if self.cfg.is_connected() {
            return self.cfg.str(&format!("page.links.{name}")).filter(|u| u.starts_with("https://") || u.starts_with("http://")).map(str::to_string);
        }
        let admin = format!("{}/filament-admin", self.url());
        Some(match name {
            "admin" => admin,
            "approval" => format!("{admin}/game-approval"),
            "settings" => format!("{admin}/description-writer-settings"),
            "game" => format!("{admin}/games/{{id}}/edit"),
            "draft" => format!("{admin}/content-writer?games%5B0%5D={{id}}"),
            _ => return None,
        })
    }

    /// Goes on with the batches a restart cut off.
    pub async fn resume(&self) {
        if let Err(e) = batch::resume(&self.db, self.laravel.clone()).await {
            tracing::error!(site = self.name, error = %format!("{e:#}"), "looking for unfinished batches failed");
        }
    }
}

pub struct Sites {
    pub home: Arc<Site>,
    connected: RwLock<Vec<Arc<Site>>>,
}

impl Sites {
    pub fn new(home: Site) -> Self {
        Self { home: Arc::new(home), connected: RwLock::default() }
    }

    fn read(&self) -> Vec<Arc<Site>> {
        self.connected.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Err: it cannot be told apart from one that is here already.
    pub fn connect(&self, site: Arc<Site>) -> Result<(), String> {
        let mut all = self.connected.write().unwrap_or_else(|e| e.into_inner());
        for other in all.iter().chain([&self.home]) {
            if other.name == site.name {
                return Err(format!("{} is connected already", site.name));
            }
            if other.cfg.queue() == site.cfg.queue() {
                return Err(format!("it has the same Redis database as {}, so they would take each other's commands", other.name));
            }
        }
        all.push(site);
        Ok(())
    }

    pub fn disconnect(&self, name: &str) {
        self.connected.write().unwrap_or_else(|e| e.into_inner()).retain(|s| s.name != name);
    }

    pub fn find(&self, name: &str) -> Option<Arc<Site>> {
        if self.home.name == name {
            return Some(self.home.clone());
        }
        self.read().into_iter().find(|s| s.name == name)
    }

    /// The home site's list, with the ones connected here marked and put in front.
    pub fn list(&self, theirs: &Value) -> Value {
        let here: Vec<String> = std::iter::once(self.home.name.clone()).chain(self.read().iter().map(|s| s.name.clone())).collect();
        let others = theirs.as_array().into_iter().flatten().filter_map(|s| s["site"].as_str()).filter(|s| !here.iter().any(|h| h == s));
        here.iter().map(|s| json!({"site": s, "connected": true})).chain(others.map(|s| json!({"site": s, "connected": false}))).collect()
    }

    /// default-src 'none' plus this page's own files and the sites' pictures.
    pub fn csp(&self) -> HeaderValue {
        let all = self.read();
        let mut from: Vec<String> = vec![];
        for base in std::iter::once(&self.home).chain(&all).flat_map(|s| s.cfg.media_bases()) {
            // Only the origin: a path here would have to match every file exactly.
            if let Ok(url) = reqwest::Url::parse(base) {
                let origin = url.origin().ascii_serialization();
                if url.has_host() && !from.contains(&origin) {
                    from.push(origin);
                }
            }
        }
        let csp = format!(
            "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' {}; connect-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'",
            from.join(" ")
        );
        HeaderValue::from_str(&csp).unwrap_or(HeaderValue::from_static("default-src 'none'"))
    }
}
