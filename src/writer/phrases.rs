//! Port of `Support\BannedPhrases` (the Replace and Flag lists).

use crate::config::Config;
use crate::php;
use crate::writer::settings::Settings;
use regex::{Captures, Regex};
use serde_json::Value;

/// `BannedPhrases::normalise`: lower case, straight apostrophe.
pub fn normalise(phrase: &str) -> String {
    php::lower(php::trim(&phrase.replace('’', "'")))
}

fn pattern(phrase: &str) -> Regex {
    let quoted = regex::escape(phrase).replace('\'', "['’]");
    Regex::new(&format!(r"(?iu)\b{quoted}\b")).expect("phrase pattern")
}

/// Stable sort, longest phrase first, as Laravel's `sortByDesc(mb_strlen)`.
fn longest_first<T>(items: &mut [(String, T)]) {
    items.sort_by(|a, b| php::mb_len(&b.0).cmp(&php::mb_len(&a.0)));
}

/// `BannedPhrases::replacements()`: phrase => replacement, longest first.
pub fn replacements(settings: &Settings, cfg: &Config) -> Vec<(String, String)> {
    let source = settings.stored("replace_phrases").cloned().unwrap_or_else(|| cfg.get("description_writer.banned_phrases").clone());
    let mut out: Vec<(String, String)> = vec![];
    let mut put = |k: String, v: String| {
        // mapWithKeys: a later duplicate key replaces the earlier value in place.
        if let Some(e) = out.iter_mut().find(|(p, _)| *p == k) {
            e.1 = v;
        } else {
            out.push((k, v));
        }
    };
    match source {
        Value::Object(map) => {
            for (phrase, with) in map {
                let with = match with {
                    Value::String(s) => s,
                    Value::Null => String::new(),
                    v => v.to_string(),
                };
                put(normalise(&phrase), with);
            }
        }
        Value::Array(list) => {
            for v in list {
                put(normalise(v.as_str().unwrap_or("")), String::new());
            }
        }
        _ => {}
    }
    longest_first(&mut out);
    out
}

/// `BannedPhrases::flags()`.
pub fn flags(settings: &Settings, cfg: &Config) -> Vec<String> {
    let source = settings.stored("flag_phrases").cloned().unwrap_or_else(|| cfg.get("description_writer.flag_phrases").clone());
    let mut out: Vec<String> = vec![];
    let items: Vec<Value> = match source {
        Value::Array(a) => a,
        Value::Object(o) => o.into_iter().map(|(_, v)| v).collect(),
        _ => vec![],
    };
    for v in items {
        let p = normalise(&match v {
            Value::String(s) => s,
            v => v.to_string(),
        });
        // filter() drops "" and "0"; unique() keeps the first.
        if !p.is_empty() && p != "0" && !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// `BannedPhrases::find()`: the phrases found, longest first.
pub fn find(text: Option<&str>, settings: &Settings, cfg: &Config) -> Vec<String> {
    let Some(text) = text.filter(|t| !php::trim(t).is_empty()) else {
        return vec![];
    };
    let mut phrases: Vec<(String, ())> = vec![];
    for p in replacements(settings, cfg).into_iter().map(|(p, _)| p).chain(flags(settings, cfg)) {
        if !phrases.iter().any(|(q, _)| *q == p) {
            phrases.push((p, ()));
        }
    }
    longest_first(&mut phrases);
    let mut hits = vec![];
    let mut haystack = php::lower(text);
    for (phrase, _) in phrases {
        let re = pattern(&phrase);
        if re.is_match(&haystack) {
            haystack = re.replace_all(&haystack, " ").into_owned();
            hits.push(phrase);
        }
    }
    hits
}

/// `BannedPhrases::replace()`: the text and the phrases replaced, keeping a
/// capital at the start of the match.
pub fn replace(text: &str, settings: &Settings, cfg: &Config) -> (String, Vec<String>) {
    let mut text = text.to_string();
    let mut replaced: Vec<String> = vec![];
    for (phrase, with) in replacements(settings, cfg) {
        let re = pattern(&phrase);
        let mut hit = false;
        text = re
            .replace_all(&text, |m: &Captures| {
                hit = true;
                let first: String = m[0].chars().take(1).collect();
                if first != php::lower(&first) {
                    let mut c = with.chars();
                    match c.next() {
                        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                        None => String::new(),
                    }
                } else {
                    with.clone()
                }
            })
            .into_owned();
        if hit && !replaced.contains(&phrase) {
            replaced.push(phrase);
        }
    }
    (text, replaced)
}
