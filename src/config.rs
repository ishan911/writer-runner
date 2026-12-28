//! The site's config.json, written by Laravel's
//! `php artisan description-writer:export-config` (bsfg spec/writer-runner.md).
//!
//! Laravel's own resolved config, so every env default and fallback is
//! Laravel's: this program never reads `.env`. Kept as JSON with typed
//! accessors, rather than one struct for every key, so a key Laravel adds does
//! not need a release here until something uses it.
//!
//! A connected site (bsfg spec/writer-runner.md, "Connecting a site") writes a
//! file with only what is its own; `Config::connected` lays it over the home
//! site's.

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Config {
    pub raw: Value,
    pub path: PathBuf,
}

/// What a connected site never gets from the home site: where its data is, who
/// may call it, and its pages. One left out is an error, or a site would read
/// and write the other's games.
const OWN: [&str; 5] = ["app", "database", "redis", "media", "page"];
const OWN_RUNNER: [&str; 5] = ["secret", "url", "listen", "api_basic_auth", "sites"];

/// A shorter secret is a placeholder or a typo, and whoever guesses it is an admin.
pub const MIN_SECRET: usize = 32;

fn read(path: &Path, how: &str) -> Result<Value> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {} ({how})", path.display()))?;
    let raw: Value = serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    if raw.get("version").and_then(Value::as_i64) != Some(1) {
        bail!("{} is not a version 1 writer-runner config", path.display());
    }
    Ok(raw)
}

/// `over` on top of `base`; objects are merged, anything else replaced.
fn merge(base: &mut Value, over: Value) {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => o.into_iter().for_each(|(k, v)| merge(b.entry(k).or_insert(Value::Null), v)),
        (b, o) => *b = o,
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        Ok(Self { raw: read(path, "run php artisan description-writer:export-config")?, path: path.to_path_buf() })
    }

    /// A connected site's config: its own file, and for the rest (AI settings,
    /// reply formats, keys) the home site's.
    pub fn connected(path: &Path, home: &Config) -> Result<Self> {
        Self::beside(read(path, "the site's own export writes it")?, path, home)
    }

    pub fn beside(own: Value, path: &Path, home: &Config) -> Result<Self> {
        let mut raw = home.raw.clone();
        let top = raw.as_object_mut().context("the home config is not an object")?;
        OWN.iter().for_each(|k| drop(top.remove(*k)));
        if let Some(runner) = raw["description_writer"]["runner"].as_object_mut() {
            OWN_RUNNER.iter().for_each(|k| drop(runner.remove(*k)));
        }
        // Its prompts are in its own database. Without one it does not write,
        // rather than write another site's way.
        if let Some(files) = raw["prompts"]["files"].as_object_mut() {
            files.retain(|k, _| k == "meta-from-text");
        }
        merge(&mut raw, own);
        raw["connected"] = true.into();
        let cfg = Self { raw, path: path.to_path_buf() };
        for key in ["app.url", "database.host", "database.database", "database.username", "redis.host"] {
            anyhow::ensure!(cfg.str(key).is_some(), "{} has no {key}", path.display());
        }
        // Redis' own default is 0, which is a site's: the commands would mix.
        anyhow::ensure!(as_int(cfg.get("redis.database")).is_some(), "{} has no redis.database", path.display());
        anyhow::ensure!(cfg.str("redis.url").is_none(), "{} has a redis.url: give host, port and database instead", path.display());
        let secret = cfg.str("description_writer.runner.secret").unwrap_or("");
        anyhow::ensure!(secret.len() >= MIN_SECRET, "{} has no secret of {MIN_SECRET} characters or more", path.display());
        Ok(cfg)
    }

    pub fn is_connected(&self) -> bool {
        self.get("connected") == &Value::Bool(true)
    }

    /// Approve puts the game on the site there, with no review after it. Only a
    /// connected site that says so: the home site's games go to its review.
    pub fn publishes(&self) -> bool {
        self.is_connected() && self.get("page.features").as_array().is_some_and(|f| f.iter().any(|v| v == "publish"))
    }

    /// The files of the sites this one is home to (WRITER_RUNNER_SITES).
    pub fn sites(&self) -> Vec<PathBuf> {
        self.get("description_writer.runner.sites").as_array().into_iter().flatten().filter_map(Value::as_str).map(PathBuf::from).collect()
    }

    /// The site's name, as Laravel's `SiteList::normalise` makes it of its address.
    pub fn host(&self) -> String {
        let url = self.str("app.url").unwrap_or("").to_lowercase();
        let host = url.split("://").last().unwrap_or("");
        host.strip_prefix("www.").unwrap_or(host).split('/').next().unwrap_or("").to_string()
    }

    /// Where its commands come in. Two sites with one queue would take each other's.
    pub fn queue(&self) -> String {
        format!("{} {}", self.redis_url().rsplit('@').next().unwrap_or(""), self.runner_key("commands"))
    }

    /// Where a media file on this disk starts, "" when that is not known. A site
    /// names one disk (`media.disk`, `media.url`) or several (`media.disks`).
    pub fn media_base(&self, disk: &str) -> &str {
        match self.get("media.disks")[disk].as_str() {
            Some(url) => url,
            None if self.str("media.disk") == Some(disk) => self.str("media.url").unwrap_or(""),
            None => "",
        }
    }

    pub fn media_bases(&self) -> Vec<&str> {
        self.get("media.disks").as_object().into_iter().flat_map(|m| m.values()).filter_map(Value::as_str).chain(self.str("media.url")).collect()
    }

    /// A value by dotted path, e.g. `description_writer.openai.timeout`.
    pub fn get(&self, path: &str) -> &Value {
        dig(&self.raw, path)
    }

    pub fn str(&self, path: &str) -> Option<&str> {
        self.get(path).as_str().filter(|s| !s.is_empty())
    }

    pub fn int(&self, path: &str, default: i64) -> i64 {
        as_int(self.get(path)).unwrap_or(default)
    }

    pub fn float(&self, path: &str, default: f64) -> f64 {
        as_float(self.get(path)).unwrap_or(default)
    }

    /// `config('description_writer.defaults')`, what Settings falls back to.
    pub fn defaults(&self) -> &Map<String, Value> {
        static EMPTY: std::sync::LazyLock<Map<String, Value>> = std::sync::LazyLock::new(Map::new);
        self.get("description_writer.defaults").as_object().unwrap_or(&EMPTY)
    }

    /// A Redis key with the connection prefix the PHP client adds to every key.
    pub fn redis_key(&self, key: &str) -> String {
        format!("{}{}", self.str("redis.prefix").unwrap_or(""), key)
    }

    pub fn runner_key(&self, name: &str) -> String {
        self.redis_key(self.str(&format!("description_writer.runner.keys.{name}")).unwrap_or(name))
    }

    pub fn mysql_url(&self) -> Result<String> {
        let db = self.get("database");
        let user = db["username"].as_str().unwrap_or("");
        let pass = db["password"].as_str().unwrap_or("");
        let name = db["database"].as_str().context("database.database missing")?;
        let enc = |s: &str| {
            s.bytes()
                .map(|b| match b {
                    b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
                    _ => format!("%{b:02X}"),
                })
                .collect::<String>()
        };
        if let Some(sock) = db["unix_socket"].as_str().filter(|s| !s.is_empty()) {
            return Ok(format!("mysql://{}:{}@localhost/{}?socket={}", enc(user), enc(pass), enc(name), enc(sock)));
        }
        let host = db["host"].as_str().unwrap_or("127.0.0.1");
        let port = as_int(&db["port"]).unwrap_or(3306);
        Ok(format!("mysql://{}:{}@{}:{}/{}", enc(user), enc(pass), host, port, enc(name)))
    }

    pub fn redis_url(&self) -> String {
        let r = self.get("redis");
        if let Some(url) = r["url"].as_str().filter(|s| !s.is_empty()) {
            return url.to_string();
        }
        let host = r["host"].as_str().unwrap_or("127.0.0.1");
        let port = as_int(&r["port"]).unwrap_or(6379);
        let db = as_int(&r["database"]).unwrap_or(0);
        let auth = match (r["username"].as_str().filter(|s| !s.is_empty()), r["password"].as_str().filter(|s| !s.is_empty())) {
            (Some(u), Some(p)) => format!("{u}:{p}@"),
            (None, Some(p)) => format!(":{p}@"),
            _ => String::new(),
        };
        format!("redis://{auth}{host}:{port}/{db}")
    }
}

pub fn dig<'a>(v: &'a Value, path: &str) -> &'a Value {
    let mut cur = v;
    for part in path.split('.') {
        cur = match cur {
            Value::Object(m) => m.get(part).unwrap_or(&Value::Null),
            Value::Array(a) => part.parse::<usize>().ok().and_then(|i| a.get(i)).unwrap_or(&Value::Null),
            _ => &Value::Null,
        };
    }
    cur
}

/// PHP's `(int)` on what a config or settings value can be: a number, a
/// numeric string or a bool.
pub fn as_int(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<f64>().ok().map(|f| f as i64),
        Value::Bool(b) => Some(*b as i64),
        _ => None,
    }
}

pub fn as_float(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        Value::Bool(b) => Some(*b as i64 as f64),
        _ => None,
    }
}

/// PHP truthiness (`if ($v)`, `(bool) $v`).
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !(s.is_empty() || s == "0"),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}
