//! What the four stages send: ports of `Support\GameFacts`,
//! `ContentGenerator`'s prompt builders and `ResearchGame::brief`.
//!
//! The code-owned lines (STAGE1_FORMAT, FENCE_RULE, …) come from config.json's
//! `fragments`, exported from the PHP constants, never from a copy here.

use crate::config::{Config, truthy};
use crate::php;
use crate::writer::settings::Settings;
use crate::writer::text::fence_wrap;
use regex::Regex;
use serde_json::{Map, Value};
use std::cmp::Ordering;
use std::sync::LazyLock;

/// A game as the prompts need it (db::load_game).
#[derive(Clone, Debug, Default)]
pub struct GameData {
    pub id: i64,
    pub name: String,
    pub developer_name: Option<String>,
    pub developer_links: Value,
    /// The translatable `text` column, decoded.
    pub text: Value,
    /// `$game->engine?->display_name`: "Html" for the iframe engine.
    pub engine: Option<String>,
    /// The game's tag ids (game_tag).
    pub tag_ids: Vec<i64>,
    pub f95: Option<F95Data>,
}

#[derive(Clone, Debug, Default)]
pub struct F95Data {
    pub thread_url: Option<String>,
    pub version: Option<String>,
    pub tags: Value,
    pub prefixes: Value,
    pub developer: Value,
    pub payload: Value,
}

pub struct Fragments<'a>(pub &'a Config);

impl Fragments<'_> {
    fn get(&self, class: &str, name: &str) -> String {
        self.0.get(&format!("fragments.{class}.{name}")).as_str().unwrap_or_default().to_string()
    }
    pub fn cg(&self, name: &str) -> String {
        self.get("ContentGenerator", name)
    }
    pub fn tg(&self, name: &str) -> String {
        self.get("TagTextGenerator", name)
    }
}

static VERSION_GROUP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\s*[\[(][^\])]*\b(v\s*\d|ver(sion)?\s*\d|\d+(\.\d+)+|ep(isode)?\.?\s*\d|final|demo|beta|alpha)[^\])]*[\])]\s*$").unwrap()
});
static VERSION_TAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\s+(v\s*\d+(\.\d+)*[a-z]?|ep\.?\s*\d+)\s*$").unwrap());
static FAILED_SEARCH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(could ?n[o'’]t|cannot|can['’]t|unable to|no (listing|information|info|results?|records?|sources?)|not (be )?(found|verified|confirmed|located))\b").unwrap()
});
static WS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());

/// `GameFacts::cleanName`.
pub fn clean_name(name: &str) -> String {
    let c = VERSION_GROUP.replace(name, "");
    let c = VERSION_TAIL.replace(&c, "");
    let c = php::trim(&c);
    if c.is_empty() { name.to_string() } else { c.to_string() }
}

fn has_error(research: &Value) -> bool {
    truthy(&research["error"])
}

/// `GameFacts::researchFacts`.
pub fn research_facts(research: Option<&Value>) -> Option<Vec<String>> {
    let r = research?;
    if has_error(r) {
        return None;
    }
    let facts: Vec<String> = match &r["facts"] {
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect::<Vec<_>>(),
        Value::String(s) => vec![s.as_str()],
        _ => vec![],
    }
    .into_iter()
    .filter(|f| !php::trim(f).is_empty())
    .filter(|f| !FAILED_SEARCH.is_match(f))
    .map(|f| php::trim(f).to_string())
    .collect();
    if facts.is_empty() { None } else { Some(facts) }
}

/// `GameFacts::researchSaidNotFound`.
pub fn research_said_not_found(research: Option<&Value>) -> bool {
    research.is_some_and(|r| !has_error(r) && r.get("found") == Some(&Value::Bool(false)))
}

/// `GameFacts::for`: nulls, "" and [] dropped.
pub fn facts(game: &GameData, research: Option<&Value>, primary_tag: Option<&str>) -> Value {
    let found = research.is_some_and(|r| !has_error(r) && r.get("found") != Some(&Value::Bool(false)));
    let researched = if found { research.and_then(|r| r["status"].as_str()) } else { None };
    let status = match researched {
        Some(s) if truthy(&Value::String(s.into())) && !s.eq_ignore_ascii_case("unknown") => Some(s.to_string()),
        _ => game.f95.as_ref().and_then(|f| list_strings(&f.prefixes).into_iter().find(|p| ["Completed", "Abandoned", "Onhold"].contains(&p.as_str()))),
    };
    let mut m = Map::new();
    let mut put = |k: &str, v: Value| {
        let empty = matches!(&v, Value::Null) || v.as_str() == Some("") || v.as_array().is_some_and(Vec::is_empty);
        if !empty {
            m.insert(k.into(), v);
        }
    };
    put("name", Value::String(clean_name(&game.name)));
    put("primary_tag", primary_tag.map(|s| Value::String(s.into())).unwrap_or(Value::Null));
    put("developer", game.developer_name.clone().map(Value::String).unwrap_or(Value::Null));
    put("status", status.map(Value::String).unwrap_or(Value::Null));
    put("verified_facts", research_facts(research).map(|f| Value::Array(f.into_iter().map(Value::String).collect())).unwrap_or(Value::Null));
    Value::Object(m)
}

fn list_strings(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a.iter().map(|x| x.as_str().map(str::to_string).unwrap_or_else(|| x.to_string())).collect(),
        Value::Object(o) => o.values().map(|x| x.as_str().map(str::to_string).unwrap_or_else(|| x.to_string())).collect(),
        Value::String(s) => vec![s.clone()],
        Value::Null => vec![],
        v => vec![v.to_string()],
    }
}

fn plain(raw: &str) -> Option<String> {
    let text = php::html_entity_decode(&php::strip_tags(raw));
    let text = WS.replace_all(&text, " ");
    let text = php::trim(&text);
    if text.is_empty() { None } else { Some(php::mb_prefix(text, 6000)) }
}

/// `GameFacts::original`: the English description as plain text.
pub fn original(game: &GameData) -> Option<String> {
    let html = match &game.text["en"] {
        Value::String(s) => s.clone(),
        _ => String::new(),
    };
    plain(&html.replace("</p>", "\n").replace("<br>", "\n").replace("<br/>", "\n").replace("<br />", "\n"))
}

/// `GameFacts::f95Description`.
pub fn f95_description(game: &GameData) -> Option<String> {
    let payload = &game.f95.as_ref()?.payload;
    let raw = match (&payload["description"], &payload["overview"]) {
        (Value::Null, o) => o,
        (d, _) => d,
    };
    plain(raw.as_str()?)
}

/// `ContentGenerator::brief`.
pub fn brief(f: &Fragments, facts: &Value, original: Option<&str>, f95: Option<&str>) -> String {
    let mut out = format!("VERIFIED FACTS about the game (from our database and research):\n{}", php::json_pretty(facts));
    for (source, text) in [("the game's scraped description", original), ("F95Zone thread", f95)] {
        if let Some(t) = text.filter(|t| !t.is_empty()) {
            out.push_str(&format!("\n\nREFERENCE TEXT ({source}). {}\n{}", f.cg("REFERENCE_FRAMING"), fence_wrap("reference", t)));
        }
    }
    out
}

/// `ContentGenerator::stage1System`: tag names in natural, case-insensitive order.
pub fn stage1_system(f: &Fragments, s: &Settings, tag_names: &[String]) -> String {
    let mut names = tag_names.to_vec();
    names.sort_by(|a, b| natcasecmp(a, b));
    format!(
        "{}\n\n{}\n\nOUR TAG LIST (suggest only these exact names): {}\n\n{}",
        s.prompt("main"),
        f.cg("FENCE_RULE"),
        names.join(", "),
        f.cg("STAGE1_FORMAT")
    )
}

/// `ContentGenerator::metaTitle`'s system: the page's "Meta title prompt"
/// (2026-12-27; the title had been built by code from research's primary tag,
/// "Visual Novel" nine times in ten, and Danny's rule never reached it).
pub fn meta_title_system(f: &Fragments, s: &Settings) -> String {
    format!("{}\n\n{}", s.prompt("meta_title"), f.cg("FENCE_RULE"))
}

/// `ContentGenerator::metaTitleUser`, byte for byte.
pub fn meta_title_user(name: &str, primary: Option<&str>, tags: &[String], text: &str) -> String {
    format!(
        "Game name: {name}\nPrimary tag picked by research: {}\nThe game's tags: {}\n\nDescription on the page:\n{}",
        primary.filter(|p| !p.is_empty()).unwrap_or("none"),
        if tags.is_empty() { "none".to_string() } else { tags.join(", ") },
        fence_wrap("reference", text)
    )
}

/// `ContentGenerator::stage1User`.
pub fn stage1_user(f: &Fragments, s: &Settings, facts: &Value, original: Option<&str>, f95: Option<&str>) -> String {
    let mut user = format!("Game: {}\n\n{}", facts["name"].as_str().unwrap_or(""), brief(f, facts, None, None));
    if !s.bool("main_reference_original") {
        return user;
    }
    for (source, text) in [("the game's scraped description", original), ("F95Zone thread", f95)] {
        if let Some(t) = text.filter(|t| !php::trim(t).is_empty()) {
            user.push_str(&format!("\n\nREFERENCE TEXT ({source}). {}\n{}", f.cg("REFERENCE_FRAMING"), fence_wrap("reference", t)));
        }
    }
    user
}

/// `ContentGenerator::scrubSystem`: the final prompt alone, not main
/// (2026-12-25, owner's choice), so the page edits the scrub on its own.
pub fn scrub_system(f: &Fragments, s: &Settings) -> String {
    format!("{}\n\n{}\n\n{}\n\n{}", s.prompt("final"), f.cg("SCRUB_RULE"), f.cg("FENCE_RULE"), f.cg("PROOFREAD_FORMAT"))
}

/// `ContentGenerator::scrubUser`.
pub fn scrub_user(f: &Fragments, v1: &str, humanized: &str, facts: &Value) -> String {
    format!(
        "{}\n\nFIRST VERSION (what you wrote first; the reference for meaning, never to copy back):\n{}\n\nTEXT TO SCRUB (after the humanizer; edit this one):\n{}",
        brief(f, facts, None, None),
        fence_wrap("first_version", v1),
        fence_wrap("humanized", humanized)
    )
}

/// `ContentGenerator::rate`'s system and user messages.
pub fn rating(f: &Fragments, s: &Settings, facts: &Value, text: &str) -> (String, String) {
    (
        format!("{}\n\n{}\n\n{}", s.prompt("rating"), f.cg("FENCE_RULE"), f.cg("RATING_FORMAT")),
        format!("{}\n\nDESCRIPTION TO SCORE:\n{}", brief(f, facts, None, None), text),
    )
}

/// Research's system prompt (ResearchGame::run).
pub fn research_system(f: &Fragments, s: &Settings) -> String {
    format!("{}\n\n{}", s.prompt("research"), f.cg("FENCE_RULE"))
}

/// "Research deeper"'s system prompt.
pub fn deep_tags_system(f: &Fragments, s: &Settings) -> String {
    format!("{}\n\n{}", s.prompt("deep_tags"), f.cg("FENCE_RULE"))
}

/// Research's brief with what is known by now: the finished text and what the
/// first research found and read. `known`: tags not to come up with again.
pub fn deep_tags_user(game: &GameData, tag_names: &[String], known: &[String], text: &str, research: Option<&Value>) -> String {
    let mut out = research_user(game, tag_names, known);
    if !php::trim(text).is_empty() {
        out.push_str(&format!("\n\nOUR DESCRIPTION of the game:\n{}", fence_wrap("description", text)));
    }
    // Facts and pages come from the web, so fenced as well.
    if let Some(facts) = research_facts(research) {
        out.push_str(&format!("\n\nFACTS FOUND BEFORE:\n{}", fence_wrap("facts", &facts.join("\n"))));
    }
    let pages = research.map(|r| list_strings(&r["sources"])).unwrap_or_default();
    if !pages.is_empty() {
        out.push_str(&format!("\n\nPAGES READ BEFORE:\n{}", fence_wrap("pages", &pages.join("\n"))));
    }
    out
}

/// `ResearchGame::brief`. `tag_names`: every tag, in id order (pluck);
/// `selected_names`: the game's, in the same order.
pub fn research_user(game: &GameData, tag_names: &[String], selected_names: &[String]) -> String {
    let f95 = game.f95.as_ref();
    let mut links: Vec<String> = vec![];
    let link_items = |v: &Value| -> Vec<Value> {
        match v {
            Value::Array(a) => a.clone(),
            Value::Object(o) => o.values().cloned().collect(),
            _ => vec![],
        }
    };
    let mut all = link_items(&game.developer_links);
    if let Some(f) = f95 {
        all.extend(link_items(&f.developer["links"]));
    }
    for l in all {
        if let Value::Object(_) = l {
            let platform = l["platform"].as_str().unwrap_or("");
            let link = l["link"].as_str().unwrap_or("");
            let line = php::trim(&format!("{platform} {link}")).to_string();
            if truthy(&Value::String(line.clone())) && !links.contains(&line) {
                links.push(line);
            }
        }
    }

    let mut lines: Vec<Option<String>> = vec![
        Some(format!("Game: {}", game.name)),
        game.developer_name.as_ref().filter(|d| truthy(&Value::String((*d).clone()))).map(|d| format!("Developer: {d}")),
        f95.and_then(|f| f.thread_url.as_ref()).filter(|u| truthy(&Value::String((*u).clone()))).map(|u| format!("F95Zone thread: {u}")),
        (!links.is_empty()).then(|| format!("Developer links:\n- {}", links.join("\n- "))),
        f95.filter(|f| truthy(&f.tags)).map(|f| {
            let names: Vec<String> = link_items(&f.tags)
                .into_iter()
                .chain(if let Value::String(_) = f.tags { vec![f.tags.clone()] } else { vec![] })
                .filter_map(|t| match t {
                    Value::Object(_) => t["title"].as_str().map(str::to_string),
                    Value::String(s) => Some(s),
                    _ => None,
                })
                .collect();
            format!("Tags on F95Zone: {}", names.join(", "))
        }),
        f95.and_then(|f| f.version.as_ref()).filter(|v| truthy(&Value::String((*v).clone()))).map(|v| format!("Version on F95Zone: {v}")),
        f95.filter(|f| truthy(&f.prefixes)).map(|f| format!("F95Zone prefixes: {}", list_strings(&f.prefixes).join(", "))),
        game.engine.as_ref().filter(|e| truthy(&Value::String((*e).clone()))).map(|e| format!("Engine on our site: {e}")),
        original(game).map(|o| format!("\nREFERENCE TEXT (the game's scraped description, from the source we scraped it from. Read this first, then search to confirm or contradict it):\n{}", fence_wrap("reference", &o))),
        f95_description(game).map(|t| format!("\nREFERENCE TEXT (F95Zone thread; written by a player who may know the game in depth. Read this first, then search to confirm or contradict it):\n{}", fence_wrap("reference", &t))),
        Some(String::new()),
        Some(format!("Already selected (never suggest these; flag any that look wrong): {}", if selected_names.is_empty() { "none".to_string() } else { selected_names.join(", ") })),
        Some(String::new()),
        Some(format!("OUR TAG LIST (use these exact names only): {}", tag_names.join(", "))),
    ];
    lines.retain(Option::is_some);
    lines.into_iter().flatten().collect::<Vec<_>>().join("\n")
}

/// PHP's `strnatcasecmp`, which `sort(SORT_NATURAL | SORT_FLAG_CASE)` uses:
/// digit runs compare as numbers, everything else case-insensitively.
pub fn natcasecmp(a: &str, b: &str) -> Ordering {
    let a: Vec<char> = a.to_lowercase().chars().collect();
    let b: Vec<char> = b.to_lowercase().chars().collect();
    let (mut i, mut j) = (0, 0);
    loop {
        while i < a.len() && a[i].is_whitespace() {
            i += 1;
        }
        while j < b.len() && b[j].is_whitespace() {
            j += 1;
        }
        match (a.get(i), b.get(j)) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ca), Some(cb)) if ca.is_ascii_digit() && cb.is_ascii_digit() => {
                let si = i;
                while i < a.len() && a[i].is_ascii_digit() {
                    i += 1;
                }
                let sj = j;
                while j < b.len() && b[j].is_ascii_digit() {
                    j += 1;
                }
                let na: String = a[si..i].iter().collect::<String>().trim_start_matches('0').to_string();
                let nb: String = b[sj..j].iter().collect::<String>().trim_start_matches('0').to_string();
                let ord = na.len().cmp(&nb.len()).then_with(|| na.cmp(&nb));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(ca), Some(cb)) => {
                if ca != cb {
                    return ca.cmp(cb);
                }
                i += 1;
                j += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The same string as ContentGenerator::metaTitleUser's Pest test.
    #[test]
    fn meta_title_user_matches_php() {
        let tags = vec!["Mystery".to_string(), "Visual Novel".to_string()];
        assert_eq!(
            meta_title_user("Total Maidness: Halloween", Some("Visual Novel"), &tags, "Help Kate and Iris."),
            "Game name: Total Maidness: Halloween\nPrimary tag picked by research: Visual Novel\nThe game's tags: Mystery, Visual Novel\n\nDescription on the page:\n<reference>\nHelp Kate and Iris.\n</reference>"
        );
        assert_eq!(meta_title_user("X", None, &[], "t"), "Game name: X\nPrimary tag picked by research: none\nThe game's tags: none\n\nDescription on the page:\n<reference>\nt\n</reference>");
    }

    #[test]
    fn cleans_versions_from_names() {
        assert_eq!(clean_name("Le Desir [v 0.2]"), "Le Desir");
        assert_eq!(clean_name("Dorm Life v0.3"), "Dorm Life");
        assert_eq!(clean_name("Game (Final)"), "Game");
        assert_eq!(clean_name("[v1]"), "[v1]");
    }

    #[test]
    fn facts_drop_empties_and_failed_lines() {
        let g = GameData { name: "Sakura Dorm Life".into(), developer_name: Some(String::new()), ..Default::default() };
        let r = json!({"found": true, "status": "Unknown", "facts": ["Nine chapters.", "Could not find a release date."]});
        assert_eq!(facts(&g, Some(&r), Some("Romance")), json!({"name": "Sakura Dorm Life", "primary_tag": "Romance", "verified_facts": ["Nine chapters."]}));
    }

    // 2026-12-25: the scrub sends the final prompt alone; main only writes.
    #[test]
    fn the_scrub_sends_the_final_prompt_not_main() {
        let cfg = crate::config::Config {
            raw: json!({"version": 1, "fragments": {"ContentGenerator": {"SCRUB_RULE": "SCRUB", "FENCE_RULE": "FENCE", "PROOFREAD_FORMAT": "FORMAT"}}}),
            path: Default::default(),
        };
        let s = Settings {
            stored: json!({"final_prompt": "EDITED FINAL"}).as_object().cloned().unwrap(),
            catalogue: json!({"main": {"setting": "main_prompt", "file": "main"}, "final": {"setting": "final_prompt", "file": "final"}}).as_object().cloned().unwrap(),
            files: json!({"main": "MAIN FILE", "final": "FINAL FILE"}).as_object().cloned().unwrap(),
            ..Default::default()
        };
        assert_eq!(scrub_system(&Fragments(&cfg), &s), "EDITED FINAL\n\nSCRUB\n\nFENCE\n\nFORMAT");
        let built_in = Settings { stored: Default::default(), ..s };
        assert_eq!(scrub_system(&Fragments(&cfg), &built_in), "FINAL FILE\n\nSCRUB\n\nFENCE\n\nFORMAT");
    }

    #[test]
    fn natural_case_insensitive_order() {
        let mut v = vec!["b", "A10", "a2", "C"];
        v.sort_by(|a, b| natcasecmp(a, b));
        assert_eq!(v, vec!["a2", "A10", "b", "C"]);
    }
}
