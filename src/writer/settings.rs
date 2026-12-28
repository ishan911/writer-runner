//! Port of `Support\Settings` and the read side of `Support\Prompts`.
//!
//! Read from `description_writer_settings` at the start of every stage, as
//! Laravel's 300 s cache would be stale by up to five minutes anyway; a stage
//! costs seconds, the query a millisecond.

use crate::config::{Config, as_float, as_int, truthy};
use serde_json::{Map, Value};

#[derive(Clone, Debug, Default)]
pub struct Settings {
    pub stored: Map<String, Value>,
    pub defaults: Map<String, Value>,
    /// `prompts.catalogue` and `prompts.files` from config.json.
    pub catalogue: Map<String, Value>,
    pub files: Map<String, Value>,
    pub pointer_key: String,
}

impl Settings {
    pub fn new(cfg: &Config, stored: Map<String, Value>) -> Self {
        Self {
            stored,
            defaults: cfg.defaults().clone(),
            catalogue: cfg.get("prompts.catalogue").as_object().cloned().unwrap_or_default(),
            files: cfg.get("prompts.files").as_object().cloned().unwrap_or_default(),
            pointer_key: cfg.str("prompts.pointer").unwrap_or("prompt_versions").to_string(),
        }
    }

    /// `Settings::get($key)`: the stored value unless it is null, else the
    /// config default.
    pub fn get(&self, key: &str) -> &Value {
        match self.stored.get(key) {
            Some(v) if !v.is_null() => v,
            _ => self.defaults.get(key).unwrap_or(&Value::Null),
        }
    }

    /// `Settings::get($key)` where the caller uses `??`: no config default.
    pub fn stored(&self, key: &str) -> Option<&Value> {
        self.stored.get(key).filter(|v| !v.is_null())
    }

    pub fn int(&self, key: &str, default: i64) -> i64 {
        as_int(self.get(key)).unwrap_or(default)
    }

    pub fn float(&self, key: &str, default: f64) -> f64 {
        as_float(self.get(key)).unwrap_or(default)
    }

    pub fn bool(&self, key: &str) -> bool {
        truthy(self.get(key))
    }

    pub fn string(&self, key: &str) -> String {
        match self.get(key) {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            v => v.to_string(),
        }
    }

    /// `Prompts::text($key)`: the saved edit, else the built-in file.
    pub fn prompt(&self, key: &str) -> String {
        // Indexing a Map panics on a key an older config.json does not have.
        let entry = self.catalogue.get(key).unwrap_or(&Value::Null);
        let setting = entry["setting"].as_str().unwrap_or("");
        match self.get(setting) {
            v if truthy(v) => v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()),
            _ => self.files.get(entry["file"].as_str().unwrap_or("")).and_then(Value::as_str).unwrap_or("").to_string(),
        }
    }

    /// `Prompts::file($name)`: a text of the code's own.
    pub fn file(&self, name: &str) -> &str {
        self.files.get(name).and_then(Value::as_str).unwrap_or("")
    }

    /// `Prompts::version($key)`: 0 is the built-in file.
    pub fn prompt_version(&self, key: &str) -> i64 {
        as_int(&self.get(&self.pointer_key.clone())[key]).unwrap_or(0)
    }
}
