//! The site's config.json, written by Laravel's
//! `php artisan description-writer:export-config` (bsfg spec/writer-runner.md).
//!
//! Laravel's own resolved config, so every env default and fallback is
//! Laravel's: this program never reads `.env`. Kept as JSON with typed
//! accessors, rather than one struct for every key, so a key Laravel adds does
//! not need a release here until something uses it.

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Config {
    pub raw: Value,
    pub path: PathBuf,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading {} (run php artisan description-writer:export-config)", path.display()))?;
        let raw: Value = serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        if raw.get("version").and_then(Value::as_i64) != Some(1) {
            bail!("{} is not a version 1 writer-runner config", path.display());
        }
        Ok(Self { raw, path: path.to_path_buf() })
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
