//! One tag's footer text through its three linked steps: the port of bsfg's
//! `TagTextWriter\Jobs\WriteTagText` and `TagTextGenerator` (bsfg
//! spec/tag-text-writer.md, "Written by the runner" in spec/writer-runner.md).
//!
//!   ① draft     ChatGPT writes it, ChatGPT scores it (quality_draft)
//!   ② humanize  Phrasly rewrites ①'s text, the site detector gives its AI %
//!   ③ final     ChatGPT fixes ②'s text (tag prompt + Final Step Prompt +
//!               SCRUB_RULE), Replace list swapped, AI % and quality, metas
//!
//! Laravel claimed the row (`TagTextWriter::claim`: status Queued, a fresh
//! run_token, every later step's text wiped). Every write here is
//! `WHERE run_token = ?`, so a row regenerated or deleted meanwhile is left
//! alone and nothing more is paid for it. Each step saves as soon as it is
//! done: a failure at ③ keeps Phrasly's text, and the next run starts at ③.
//! Nothing here touches `tags`.

use super::{Ctx, chat_options, detect, fake_humanize};
use crate::db::{self, Pool};
use crate::php;
use crate::providers::phrasly;
use crate::providers::{CallError, StageUsage};
use crate::writer::prompts::Fragments;
use crate::writer::settings::Settings;
use crate::writer::{phrases, text};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use sqlx::Row;

pub const STEPS: [&str; 3] = ["draft", "humanize", "final"];

/// `WriteTagText::FAILED_AT`, by the status the run had set when it failed.
fn failed_at(status: &str) -> Option<&'static str> {
    match status {
        "writing" => Some("Step 1 (AI draft)"),
        "humanizing" => Some("Step 2 (Phrasly)"),
        "finalizing" => Some("Step 3 (Final)"),
        _ => None,
    }
}

/// The row as this run sees it.
#[derive(Debug, Clone)]
pub struct TagRow {
    pub id: i64,
    pub name: String,
    pub meaning: Option<String>,
    pub status: String,
    pub text_draft: Option<String>,
    pub text_humanized: Option<String>,
    pub phrasly_runs: i64,
}

pub async fn run(ctx: &Ctx, id: i64, token: &str, from: &str, fresh: bool) {
    // A tag holds one of the stages' slots for its whole run, so tags and
    // games together never exceed the cap the server was sized for.
    let Ok(_slot) = ctx.caps.stages.clone().acquire_owned().await else { return };
    match steps(ctx, id, token, from, fresh).await {
        Ok(true) => tracing::info!(tag_text = id, from, "tag text written"),
        Ok(false) => tracing::info!(tag_text = id, "tag text no longer this run's, stopped"),
        Err(e) => {
            let msg = format!("{e:#}");
            tracing::warn!(tag_text = id, error = %msg, "tag text failed");
            if let Err(e) = failed(&ctx.db, id, token, &msg).await {
                tracing::error!(tag_text = id, error = %e, "could not mark the tag text failed");
            }
        }
    }
}

/// Ok(false): the row is not this run's any more (deleted, or claimed again).
async fn steps(ctx: &Ctx, id: i64, token: &str, from: &str, fresh: bool) -> Result<bool> {
    let at = STEPS.iter().position(|s| *s == from).ok_or_else(|| anyhow!("Unknown step {from}."))?;
    let Some(mut row) = load(&ctx.db, id, token).await? else { return Ok(false) };
    let s = Settings::new(&ctx.cfg, db::settings(&ctx.db).await?);
    let f = Fragments(&ctx.cfg);
    // A config.json from before the tag texts moved here would send empty prompts, and be billed.
    anyhow::ensure!(!f.tg("DRAFT_FORMAT").is_empty() && !s.prompt("tag_text").trim().is_empty(), "The runner has no tag text prompt yet: run description-writer:export-config and restart it.");
    let usage = StageUsage::default();

    // ① ChatGPT draft.
    if at == 0 {
        if !write(&ctx.db, id, token, &[("status", json!("writing"))]).await? {
            return Ok(false);
        }
        let draft = draft(ctx, &s, &f, &row, &usage).await?;
        let quality = rate(ctx, &s, &f, &row, &draft, &usage).await?;
        if !write(&ctx.db, id, token, &[("text_draft", json!(draft)), ("quality_draft", json!(quality)), ("phrasly_runs", json!(0))]).await? {
            return Ok(false);
        }
        row.text_draft = Some(draft);
        row.phrasly_runs = 0;
    }

    // ② Phrasly, on ①'s saved text.
    if at <= 1 {
        if !write(&ctx.db, id, token, &[("status", json!("humanizing"))]).await? {
            return Ok(false);
        }
        let input = row.text_draft.clone().unwrap_or_default();
        let opts = phrasly::Opts::from(&s);
        let mode = opts.mode;
        let humanized = humanize(ctx, &input, &opts, fresh, &usage).await?;
        let (ai, _, _) = detect(ctx, &humanized, &usage).await?;
        if !write(
            &ctx.db,
            id,
            token,
            &[
                ("text_humanized", json!(humanized)),
                ("ai_human_humanized", json!(human(ai))),
                ("phrasly_mode", json!(mode)),
                ("phrasly_runs", json!(row.phrasly_runs + 1)),
            ],
        )
        .await?
        {
            return Ok(false);
        }
        row.text_humanized = Some(humanized);
    }

    // ③ ChatGPT fixes ②'s saved text, with ①'s as the meaning reference.
    if !write(&ctx.db, id, token, &[("status", json!("finalizing"))]).await? {
        return Ok(false);
    }
    let fixed = finalize(ctx, &s, &f, &row, row.text_draft.as_deref().unwrap_or(""), row.text_humanized.as_deref().unwrap_or(""), &usage).await?;
    // Brief §5, as the games' stage ③: only the Replace list is swapped, in code.
    let (final_text, _) = phrases::replace(&fixed, &s, &ctx.cfg);
    let (ai, _, _) = detect(ctx, &final_text, &usage).await?;
    let quality = rate(ctx, &s, &f, &row, &final_text, &usage).await?;
    let pass = ai <= s.int("target_ai", 20);
    let done = write(
        &ctx.db,
        id,
        token,
        &[
            ("words", json!(count_words(&final_text))),
            ("text_final", json!(final_text)),
            ("meta_title", json!(meta(&ctx.cfg, &row.name, "title"))),
            ("meta_description", json!(meta(&ctx.cfg, &row.name, "description"))),
            ("ai_human", json!(human(ai))),
            ("quality_final", json!(quality)),
            ("status", json!(if pass { "ready" } else { "ai" })),
            ("error", Value::Null),
            ("written_at", json!(db::now_sql())),
            ("edited_at", Value::Null),
            // Last: every write above is conditional on it.
            ("run_token", Value::Null),
        ],
    )
    .await?;
    Ok(done)
}

/// `TagTextGenerator::draft`.
async fn draft(ctx: &Ctx, s: &Settings, f: &Fragments<'_>, row: &TagRow, usage: &StageUsage) -> Result<String> {
    let system = format!("{}\n\n{}\n\n{}", s.prompt("tag_text"), f.cg("FENCE_RULE"), f.tg("DRAFT_FORMAT"));
    let answer = {
        let _p = ctx.caps.openai.acquire().await?;
        ctx.openai.chat(&system, &brief(row), &chat_options(s), usage).await?
    };
    let t = php::trim(&answer).to_string();
    if t.is_empty() {
        bail!("OpenAI returned an empty text.");
    }
    Ok(t)
}

/// `TagTextGenerator::finalize`.
async fn finalize(ctx: &Ctx, s: &Settings, f: &Fragments<'_>, row: &TagRow, draft: &str, humanized: &str, usage: &StageUsage) -> Result<String> {
    let (system, user) = finalize_messages(s, f, row, draft, humanized);
    let answer = {
        let _p = ctx.caps.openai.acquire().await?;
        ctx.openai.chat(&system, &user, &chat_options(s), usage).await?
    };
    let t = php::trim(&text::strip_markdown(&text::fence_strip(&answer))).to_string();
    if t.is_empty() {
        bail!("OpenAI returned an empty final text.");
    }
    Ok(t)
}

pub fn finalize_messages(s: &Settings, f: &Fragments, row: &TagRow, draft: &str, humanized: &str) -> (String, String) {
    (
        [s.prompt("tag_text"), s.prompt("tag_text_final"), f.cg("SCRUB_RULE"), f.cg("FENCE_RULE"), f.tg("FINAL_FORMAT")].join("\n\n"),
        format!(
            "{}\n\nFIRST VERSION (what you wrote first; the reference for meaning, never to copy back):\n{}\n\nTEXT TO SCRUB (after the humanizer; edit this one):\n{}",
            brief(row),
            text::fence_wrap("first_version", draft),
            text::fence_wrap("humanized", humanized)
        ),
    )
}

/// `TagTextGenerator::rate`: 1 to 10.
async fn rate(ctx: &Ctx, s: &Settings, f: &Fragments<'_>, row: &TagRow, t: &str, usage: &StageUsage) -> Result<i64> {
    let system = format!("{}\n\n{}\n\n{}", s.prompt("tag_text_rating"), f.cg("FENCE_RULE"), f.cg("RATING_FORMAT"));
    let user = format!("{}\n\nTEXT TO SCORE:\n{}", brief(row), text::fence_wrap("reference", t));
    let data = {
        let _p = ctx.caps.openai.acquire().await?;
        ctx.openai.json(&system, &user, &chat_options(s), usage).await?
    };
    rating(data.get("rating").unwrap_or(&Value::Null)).context("No rating in the OpenAI answer.")
}

/// PHP's is_numeric + `max(1, min(10, (int) round((float) $value)))`.
pub fn rating(v: &Value) -> Option<i64> {
    let n = match v {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => php::trim(s).parse::<f64>().ok()?,
        _ => return None,
    };
    Some((n.round() as i64).clamp(1, 10))
}

/// `TagTextGenerator::brief`: the tag and, when it is one of ours, its meaning.
pub fn brief(row: &TagRow) -> String {
    let mut out = format!("Tag: {}", row.name);
    let meaning = php::trim(row.meaning.as_deref().unwrap_or(""));
    if !meaning.is_empty() {
        out.push_str(&format!("\n\nThe tag's meaning on the site:\n{}", text::fence_wrap("reference", meaning)));
    }
    out
}

/// Phrasly behind its cap, through the games' cache key: one text is never
/// paid for twice, whichever page asked. `fresh` (Regenerate Phrasly text)
/// skips the cache: a new answer is the point.
async fn humanize(ctx: &Ctx, input: &str, opts: &phrasly::Opts, fresh: bool, usage: &StageUsage) -> Result<String, CallError> {
    let driver = ctx.cfg.str("description_writer.humanizer.driver").unwrap_or("phrasly").to_string();
    let kind = format!("humanize:{driver}:{}", opts.cache_tag());
    if !fresh && let Some(t) = ctx.redis.result_get(&kind, input).await.and_then(|v| v.as_str().map(str::to_string)) {
        return Ok(t);
    }
    let t = match driver.as_str() {
        "fake" => fake_humanize(input),
        "phrasly" => {
            let _p = ctx.caps.phrasly.acquire().await.map_err(|e| CallError::Service(e.to_string()))?;
            ctx.phrasly.humanize(input, opts, usage).await?
        }
        other => return Err(CallError::Service(format!("Humanizer driver {other} is not supported by the writer runner."))),
    };
    ctx.redis.result_put(&kind, input, &Value::String(t.clone())).await;
    Ok(t)
}

fn human(ai: i64) -> i64 {
    (100 - ai).clamp(0, 100)
}

/// `TagText::countWords`.
pub fn count_words(t: &str) -> i64 {
    php::trim(t).split_whitespace().count() as i64
}

/// `TagTextMeta`: the long template when it fits, else the short one, else
/// cut at the last space that fits. Never over the limit.
pub fn meta(cfg: &crate::config::Config, tag: &str, which: &str) -> String {
    let get = |k: &str| cfg.str(&format!("description_writer.tag_text.{k}")).unwrap_or("").to_string();
    let limit = cfg.int(&format!("description_writer.tag_text.{which}_max"), if which == "title" { 55 } else { 160 }).max(1) as usize;
    let mut last = String::new();
    for template in [get(which), get(&format!("{which}_short"))] {
        last = template.replace("{tag}", tag);
        if last.chars().count() <= limit {
            return last;
        }
    }
    let cut: String = last.chars().take(limit).collect();
    let kept = match cut.rfind(' ') {
        Some(i) if i > 0 => &cut[..i],
        _ => &cut[..],
    };
    kept.trim_end_matches([' ', ':', ',', '.']).to_string()
}

// ---- the row -------------------------------------------------------------------

async fn load(db: &Pool, id: i64, token: &str) -> Result<Option<TagRow>> {
    let r = sqlx::query(
        "SELECT t.id, t.name, t.status, t.text_draft, t.text_humanized, t.phrasly_runs, g.translation_meaning \
         FROM tag_texts t LEFT JOIN tags g ON g.id = t.tag_id WHERE t.id = ? AND t.run_token = ?",
    )
    .bind(id)
    .bind(token)
    .fetch_optional(db)
    .await?;
    Ok(r.map(|r| TagRow {
        id: r.get::<u64, _>("id") as i64,
        name: r.get("name"),
        meaning: r.try_get("translation_meaning").ok().flatten(),
        status: r.get("status"),
        text_draft: r.get("text_draft"),
        text_humanized: r.get("text_humanized"),
        phrasly_runs: i64::from(r.get::<u8, _>("phrasly_runs")),
    }))
}

/// Only while the row is this run's. False: stop, and pay for nothing more.
async fn write(db: &Pool, id: i64, token: &str, fields: &[(&str, Value)]) -> Result<bool> {
    let set: Vec<String> = fields.iter().map(|(k, _)| format!("`{k}` = ?")).collect();
    let sql = format!("UPDATE tag_texts SET {}, updated_at = ? WHERE id = ? AND run_token = ?", set.join(", "));
    let mut q = sqlx::query(sqlx::AssertSqlSafe(sql));
    for (_, v) in fields {
        q = match v {
            Value::Null => q.bind(None::<String>),
            Value::Number(n) => q.bind(n.as_i64()),
            Value::String(s) => q.bind(s.clone()),
            other => q.bind(other.to_string()),
        };
    }
    let r = q.bind(db::now_sql()).bind(id).bind(token).execute(db).await?;
    Ok(r.rows_affected() == 1)
}

/// `WriteTagText::failed`: the step that failed named in `error`.
async fn failed(db: &Pool, id: i64, token: &str, msg: &str) -> Result<()> {
    let status: Option<String> = sqlx::query_scalar("SELECT status FROM tag_texts WHERE id = ? AND run_token = ?").bind(id).bind(token).fetch_optional(db).await?;
    let Some(status) = status else { return Ok(()) };
    let error: String = match failed_at(&status) {
        Some(step) => format!("{step} failed. {msg}"),
        None => msg.to_string(),
    }
    .chars()
    .take(1000)
    .collect();
    sqlx::query("UPDATE tag_texts SET status = 'failed', error = ?, run_token = NULL, updated_at = ? WHERE id = ? AND run_token = ?")
        .bind(error)
        .bind(db::now_sql())
        .bind(id)
        .bind(token)
        .execute(db)
        .await?;
    Ok(())
}

/// For a restart: true while the row is still claimed by this token.
pub async fn still_claimed(db: &Pool, id: i64, token: &str) -> Result<bool> {
    let n: Option<u64> = sqlx::query_scalar("SELECT id FROM tag_texts WHERE id = ? AND run_token = ? AND status IN ('queued','writing','humanizing','finalizing')")
        .bind(id)
        .bind(token)
        .fetch_optional(db)
        .await?;
    Ok(n.is_some())
}

/// For a restart: the step to go on from. The status says how far the run
/// got, and a step is only marked once the one before it is saved, so what
/// was paid for is not paid again. Never earlier than asked.
pub async fn resume_from(db: &Pool, id: i64, asked: &str) -> Result<String> {
    let status: String = sqlx::query_scalar("SELECT status FROM tag_texts WHERE id = ?").bind(id).fetch_one(db).await?;
    let reached = match status.as_str() {
        "humanizing" => 1,
        "finalizing" => 2,
        _ => 0,
    };
    let asked = STEPS.iter().position(|s| *s == asked).unwrap_or(0);
    Ok(STEPS[reached.max(asked)].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(meaning: Option<&str>) -> TagRow {
        TagRow { id: 1, name: "Big Tits".into(), meaning: meaning.map(str::to_string), status: "writing".into(), text_draft: None, text_humanized: None, phrasly_runs: 0 }
    }

    #[test]
    fn brief_fences_the_meaning() {
        assert_eq!(brief(&row(None)), "Tag: Big Tits");
        assert_eq!(brief(&row(Some("  "))), "Tag: Big Tits");
        let b = brief(&row(Some(" Large breasts ")));
        assert!(b.starts_with("Tag: Big Tits\n\nThe tag's meaning on the site:\n"));
        assert!(b.contains("Large breasts") && b.contains("<reference"));
    }

    #[test]
    fn rating_as_php() {
        assert_eq!(rating(&json!(8)), Some(8));
        assert_eq!(rating(&json!("7.5")), Some(8));
        assert_eq!(rating(&json!(14)), Some(10));
        assert_eq!(rating(&json!(0)), Some(1));
        assert_eq!(rating(&json!("good")), None);
        assert_eq!(rating(&Value::Null), None);
    }

    #[test]
    fn words_and_steps() {
        assert_eq!(count_words("  one two\n\nthree  "), 3);
        assert_eq!(count_words(""), 0);
        assert_eq!(failed_at("humanizing"), Some("Step 2 (Phrasly)"));
        assert_eq!(failed_at("queued"), None);
    }

    #[test]
    fn metas_fit() {
        let cfg = crate::config::Config { path: Default::default(), raw: json!({"description_writer": {"tag_text": {
            "title_max": 55, "description_max": 160,
            "title": "{tag} Porn Games: Play Free Online", "title_short": "{tag} Porn Games",
            "description": "Play free {tag} porn games in your browser.", "description_short": "Play {tag}."
        }}}) };
        assert_eq!(meta(&cfg, "2D Game", "title"), "2D Game Porn Games: Play Free Online");
        assert_eq!(meta(&cfg, "Breast Expansion And Growth", "title"), "Breast Expansion And Growth Porn Games");
        let long = meta(&cfg, &"Word ".repeat(20), "title");
        assert!(long.chars().count() <= 55 && !long.ends_with(' '), "{long}");
    }
}
