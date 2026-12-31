//! The review table's rows, read from Laravel's tables.
//!
//! `problem`, `flagged` and `meta_problem` are Laravel's rules
//! (`Support\PageRules`, `DescriptionDraft::failReason` / `metaProblem`) in a
//! second language, because every row needs them and a call per row would not
//! do. tests/fixtures/writer-page-cases.json is run by both; Laravel's side has
//! the last word when something is approved.

use crate::config::{as_int, truthy};
use crate::db::{Pool, int_col, json_col, settings};
use crate::php;
use crate::pipeline::CANCELLED;
use crate::writer::settings::Settings;
use crate::writer::{meta, text};
use anyhow::Result;
use serde::Serialize;
use serde_json::Value;
use sqlx::Row as _;
use std::collections::{HashMap, HashSet};

/// The settings and config the rules compare with.
#[derive(Clone, Debug)]
pub struct Limits {
    pub target_ai: i64,
    pub min_quality: i64,
    pub min_tags: usize,
    pub min_words: usize,
    pub words_ok: usize,
    pub meta_min: i64,
    pub meta_max: i64,
}

impl Limits {
    pub async fn read(db: &Pool, cfg: &crate::config::Config) -> Result<Self> {
        let s = Settings::new(cfg, settings(db).await?);
        let page = |k: &str, d: i64| cfg.int(&format!("description_writer.page.{k}"), d).max(0) as usize;
        Ok(Self {
            target_ai: s.int("target_ai", 20),
            min_quality: s.int("bulk_min_quality", 8),
            min_tags: page("min_tags", 6),
            min_words: page("min_words", 50),
            words_ok: page("words_ok", 90),
            meta_min: s.int("meta_min", 120),
            meta_max: cfg.int("game_review.meta_description_max", 160),
        })
    }
}

/// What the rules look at, whichever way it was read.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub status: String,
    pub ai_after: Option<i64>,
    pub ai_stale: bool,
    pub banned_hits: Vec<String>,
    pub meta_unique: bool,
    pub quality: Option<i64>,
    pub words: usize,
    pub tags: usize,
}

/// `PageRules::problem`: why the row is not clean, in the words a person reads.
pub fn problem(f: &Facts, l: &Limits) -> Option<String> {
    if f.status != "ready" {
        return Some("not ready".into());
    }
    let Some(ai) = f.ai_after else { return Some("no AI % yet".into()) };
    if f.ai_stale {
        return Some("edited, AI % not re-checked".into());
    }
    if ai > l.target_ai {
        return Some(format!("AI {ai}%, target {}%", l.target_ai));
    }
    if !f.banned_hits.is_empty() {
        return Some(format!("flagged wording: \"{}\"", f.banned_hits.join("\", \"")));
    }
    if !f.meta_unique {
        return Some("meta description failed its check".into());
    }
    let Some(q) = f.quality else { return Some("no Content Quality score".into()) };
    if q < l.min_quality {
        return Some(format!("Content Quality {q}/10, bulk approve needs {}", l.min_quality));
    }
    if f.words < l.min_words {
        return Some(format!("only {} words, needs {}", f.words, l.min_words));
    }
    if f.tags < l.min_tags {
        return Some(format!("only {} tags, needs {}", f.tags, l.min_tags));
    }
    None
}

/// `PageRules::flaggedAsAi`.
pub fn flagged(f: &Facts, l: &Limits) -> bool {
    matches!(f.status.as_str(), "ready" | "attention" | "waiting") && f.ai_after.is_some_and(|ai| ai > l.target_ai)
}

/// `DescriptionDraft::metaProblem`'s short badge. The length is counted again;
/// any other reason is in the Activity note the check left.
pub fn meta_problem(description: &str, activity: &Value, l: &Limits) -> String {
    if php::trim(description).is_empty() {
        return "Missing".into();
    }
    if let Some(p) = meta::length_problem(description, l.meta_min, l.meta_max) {
        return format!("{} ({})", if p.contains("only") { "Too short" } else { "Too long" }, php::mb_len(description));
    }
    let why = activity
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .filter_map(|e| e["message"].as_str())
        .find_map(|m| m.strip_prefix("Meta description: "))
        .unwrap_or("");
    [("identical", "Duplicate"), ("too similar", "Too similar"), ("reuses wording", "Copies text")]
        .iter()
        .find(|(word, _)| why.contains(word))
        .map_or("Check failed", |(_, badge)| badge)
        .into()
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Row {
    pub id: i64,
    pub game_id: i64,
    pub game: String,
    pub engine: String,
    /// When the text was finished (or last changed), UTC.
    pub at: String,
    /// The last batch started on this page that wrote it; None if only
    /// Content Writer did. The page shows the current batch's games and keeps
    /// the rest behind "Earlier", or the list grows with every batch.
    pub run: Option<i64>,
    /// ready, attention, running, waiting, queued, or sent (approved).
    pub status: &'static str,
    /// The stage running now (0 to 3), or the last one done.
    pub stage: i64,
    pub label: String,
    pub ai: Option<i64>,
    /// {ai, mixed, human}; null where the detector gives one number (dev).
    pub classes: Value,
    pub words: usize,
    pub quality: Option<i64>,
    pub added: Vec<Chip>,
    pub suggested: Vec<Chip>,
    pub shots: i64,
    pub cover: Option<String>,
    /// The cover as uploaded, for a thumbnail the CDN does not have (13 of the
    /// 43 unpublished games on live, 2026-12-21).
    pub cover_full: Option<String>,
    pub meta_ok: bool,
    pub meta: String,
    pub clean: bool,
    pub flagged: bool,
    pub problem: Option<String>,
    /// Why the game cannot go live, where Approve publishes. The site itself
    /// has the last word; this is so that nobody has to press Approve to hear it.
    pub blocked: Option<&'static str>,
    /// Someone changed the text by hand: worth saying before it is rewritten.
    pub edited: bool,
    /// Approved with a copy of what it replaced (bsfg `UndoApproval`). Laravel
    /// decides; this only greys the button of the older ones out.
    pub can_undo: bool,
    /// "Research deeper": running, done, failed, or "" when never asked.
    pub deeper: String,
    /// The tags the last one found.
    pub fresh: Vec<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Chip {
    pub id: i64,
    pub name: String,
    /// On the game itself, so not this page's to take off.
    pub on_game: bool,
}

/// `<media url>/<id>/<file>`, or its `thumb` conversion, which the media
/// library always makes a JPG. None on an unknown disk (no `base`): its address
/// is not ours to guess.
pub fn media_url(base: &str, id: i64, file: &str, thumb: bool) -> Option<String> {
    if base.is_empty() {
        return None;
    }
    let enc = |s: &str| {
        s.bytes()
            .map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
            .collect::<String>()
    };
    let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
    Some(if thumb { format!("{base}/{id}/conversions/{}-thumb.jpg", enc(stem)) } else { format!("{base}/{id}/{}", enc(file)) })
}

/// Laravel's morph name for a game in `media`.
const GAME: &str = "App\\Models\\Game";

/// The drafts the page shows: everything with a text or a stage running. An
/// approved one stays until its game is published, then its review is over; a
/// deleted game's draft and one only picked in Content Writer are left out.
/// `w`: the drafts of a batch that no slot has taken yet.
const SHOWN: &str = "g.deleted_at IS NULL
    AND (d.status NOT IN ('approved', 'translated') OR g.published_at IS NULL)
    AND (d.status <> 'waiting' OR COALESCE(d.final_text, '') <> '' OR COALESCE(d.text_step1, '') <> '' OR w.draft_id IS NOT NULL)";

/// Where Approve publishes, a published text is still one to undo for a while.
const JUST_PUBLISHED: &str = "d.status = 'approved' AND d.before_approval IS NOT NULL AND d.approved_at >= UTC_TIMESTAMP() - INTERVAL 7 DAY AND g.deleted_at IS NULL";

/// What would make the site refuse to publish a game, by the name `blocked`
/// knows it by: jerkdolls' `games.WhyNotLive` and `mayGoLive`, but for its
/// blocked words, which it leaves out before anything is written. Only for a
/// site where Approve publishes: the home site has no `game_holds`.
const NOT_LIVE: &str = "CASE WHEN EXISTS(SELECT 1 FROM game_holds h WHERE h.game_id = g.id AND h.state <> 'cleared') THEN 'held'
    WHEN g.game_url LIKE '/games2-pending/%' THEN 'file'
    WHEN NOT EXISTS(SELECT 1 FROM media m WHERE m.model_type = 'App\\\\Models\\\\Game' AND m.model_id = g.id AND m.collection_name = 'images') THEN 'cover' END";

fn blocked(by: &str) -> &'static str {
    match by {
        "held" => "a report took this game off the site",
        "file" => "its game file is not copied yet",
        _ => "it has no cover image",
    }
}

/// Differs when a draft or a batch changed; None while something changed in
/// the last seconds, as the times are whole seconds. Cheap, so a page left open
/// does not read every draft every two seconds. A tag put on a game elsewhere is
/// not in it: that is what Refresh is for.
pub async fn mark(db: &Pool) -> Result<Option<String>> {
    let r = sqlx::query(
        "SELECT CAST(MAX(d.updated_at) AS CHAR) at, COUNT(*) n,
                (SELECT CONCAT_WS('/', MAX(i.updated_at), COUNT(*), SUM(i.status = 'queued')) FROM writer_run_items i) items
         FROM description_drafts d",
    )
    .fetch_one(db)
    .await?;
    let at: Option<String> = r.try_get("at")?;
    let recent = (chrono::Utc::now() - chrono::TimeDelta::seconds(4)).format("%Y-%m-%d %H:%M:%S").to_string();
    if at.as_deref().is_some_and(|a| a >= recent.as_str()) {
        return Ok(None);
    }
    Ok(Some(format!("{at:?} {:?} {:?}", int_col(&r, "n")?, r.try_get::<Option<String>, _>("items")?)))
}

pub async fn all(db: &Pool, cfg: &crate::config::Config, l: &Limits) -> Result<Vec<Row>> {

    let mut on_game: HashMap<i64, Vec<(i64, String)>> = HashMap::new();
    for r in sqlx::query(
        "SELECT gt.game_id, t.id, t.name FROM game_tag gt JOIN tags t ON t.id = gt.tag_id
         WHERE t.deleted_at IS NULL AND gt.game_id IN (SELECT game_id FROM description_drafts) ORDER BY t.name",
    )
    .fetch_all(db)
    .await?
    {
        on_game.entry(int_col(&r, "game_id")?.unwrap_or(0)).or_default().push((int_col(&r, "id")?.unwrap_or(0), r.try_get("name")?));
    }

    let mut shots: HashMap<i64, i64> = HashMap::new();
    let mut covers: HashMap<i64, (String, String)> = HashMap::new();
    for r in sqlx::query(
        "SELECT id, model_id, collection_name, disk, file_name, COALESCE(JSON_VALUE(generated_conversions, '$.thumb'), '') AS thumb
         FROM media WHERE model_type = ? AND collection_name IN ('images', 'screenshots')
           AND model_id IN (SELECT game_id FROM description_drafts) ORDER BY order_column, id",
    )
    .bind(GAME)
    .fetch_all(db)
    .await?
    {
        let game = int_col(&r, "model_id")?.unwrap_or(0);
        if r.try_get::<String, _>("collection_name")? == "screenshots" {
            *shots.entry(game).or_default() += 1;
        } else if !covers.contains_key(&game) {
            let thumb = matches!(r.try_get::<String, _>("thumb")?.as_str(), "1" | "true");
            let (id, on, file) = (int_col(&r, "id")?.unwrap_or(0), r.try_get::<String, _>("disk")?, r.try_get::<String, _>("file_name")?);
            if let (Some(small), Some(full)) = (media_url(cfg.media_base(&on), id, &file, thumb), media_url(cfg.media_base(&on), id, &file, false)) {
                covers.insert(game, (small, full));
            }
        }
    }

    // The page batch a row is listed under: the last Generate one it was in. A
    // batch Regenerate opened is left out, or a regenerated game would leave
    // the list it was in (Danny, 2026-12-23: "removing all the others").
    const LISTED: &str = crate::web::batch::LISTED;
    let publishes = cfg.publishes();
    let shown = if publishes { format!("(({SHOWN}) OR ({JUST_PUBLISHED}))") } else { SHOWN.to_string() };
    let not_live = if publishes { NOT_LIVE } else { "NULL" };
    let sql = format!(
        "SELECT d.id, d.game_id, CAST({not_live} AS CHAR) AS not_live, g.published_at IS NOT NULL AS live, d.status, d.stage_running, d.step, d.attention_reason, d.ai_after, d.ai_stale, d.ai_classes_after,
                d.rating_3, d.edited, d.before_approval IS NOT NULL AS can_undo, d.meta_title, d.meta_description, d.meta_unique, d.meta_tags, d.tag_research, d.banned_hits,
                COALESCE(NULLIF(d.final_text, ''), d.text_step1) AS body,
                IF(d.meta_unique = 0, d.activity, NULL) AS notes,
                CAST(COALESCE(d.finished_at, d.updated_at, d.created_at) AS CHAR) AS at,
                d.error, w.draft_id IS NOT NULL AS queued, w.stage AS from_stage, b.run, g.name AS game, CAST(IF(e.deleted_at IS NULL, IF(e.slug = 'iframe', 'Html', e.name), NULL) AS CHAR) AS engine
         FROM description_drafts d JOIN games g ON g.id = d.game_id LEFT JOIN engines e ON e.id = g.engine_id
         LEFT JOIN (SELECT i.draft_id, MAX(i.stage) AS stage FROM writer_run_items i JOIN writer_runs r ON r.id = i.run_id
                    WHERE i.status = 'queued' AND r.status IN ('running', 'paused') GROUP BY i.draft_id) w ON w.draft_id = d.id
         LEFT JOIN (SELECT i.draft_id, MAX(i.run_id) AS run FROM writer_run_items i JOIN writer_runs r ON r.id = i.run_id
                    WHERE r.source = 'page' AND {LISTED} GROUP BY i.draft_id) b ON b.draft_id = d.id
         WHERE {shown} ORDER BY COALESCE(d.finished_at, d.updated_at, d.created_at) DESC, d.id DESC"
    );
    let mut rows = vec![];
    let lost_after = cfg.int("description_writer.page.tag_research_minutes", 60);
    // Audited: `shown` and `not_live` are made of the constants above.
    for r in sqlx::query(sqlx::AssertSqlSafe(sql)).fetch_all(db).await? {
        let game_id = int_col(&r, "game_id")?.unwrap_or(0);
        let mut status: String = r.try_get("status")?;
        // In a batch and not started: Laravel calls the claimed ones Running.
        if int_col(&r, "queued")?.unwrap_or(0) != 0 {
            status = "queued".into();
        }
        let busy = matches!(status.as_str(), "queued" | "running");
        let tags = on_game.get(&game_id).cloned().unwrap_or_default();
        let (added, suggested) = chips(&tags, &json_col(&r, "meta_tags"));
        let body: Option<String> = r.try_get("body")?;
        let (deeper, fresh) = deeper(&json_col(&r, "tag_research"), lost_after);
        let title: Option<String> = r.try_get("meta_title")?;
        let description = r.try_get::<Option<String>, _>("meta_description")?.unwrap_or_default();
        let facts = Facts {
            status: status.clone(),
            ai_after: int_col(&r, "ai_after")?,
            ai_stale: int_col(&r, "ai_stale")?.unwrap_or(0) != 0,
            banned_hits: json_col(&r, "banned_hits").as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect(),
            meta_unique: int_col(&r, "meta_unique")?.unwrap_or(0) != 0,
            quality: int_col(&r, "rating_3")?,
            words: text::word_count(body.as_deref()),
            tags: added.len() + suggested.len(),
        };
        let has_title = title.as_deref().is_some_and(|t| !php::trim(t).is_empty());
        let meta_ok = facts.meta_unique && has_title;
        // A rewrite waiting for its turn: where it will start, not where the old text ended.
        let last = if status == "queued" { int_col(&r, "from_stage")? } else { int_col(&r, "step")? };
        let stage = int_col(&r, "stage_running")?.or(last).unwrap_or(0).clamp(0, 3);
        let reason: Option<String> = r.try_get("attention_reason")?;
        let meta = match (meta_ok, has_title) {
            (true, _) => "Title + description".to_string(),
            (_, false) => "No title".to_string(),
            _ => meta_problem(&description, &json_col(&r, "notes"), l),
        };
        let blocked = r.try_get::<Option<String>, _>("not_live")?.filter(|_| matches!(status.as_str(), "ready" | "attention")).map(|by| blocked(&by));
        let problem = blocked.map(str::to_string).or_else(|| problem(&facts, l));
        rows.push(Row {
            id: int_col(&r, "id")?.unwrap_or(0),
            game_id,
            game: r.try_get("game")?,
            engine: r.try_get::<Option<String>, _>("engine")?.unwrap_or_default(),
            // While it runs this changes with every note; the page shows no time then.
            at: r.try_get::<Option<String>, _>("at")?.filter(|_| !busy).map(|t| format!("{}Z", t.replacen(' ', "T", 1))).unwrap_or_default(),
            run: int_col(&r, "run")?,
            label: match r.try_get::<Option<String>, _>("error")? {
                Some(e) if status == "attention" && e == CANCELLED => "Stopped part-way".into(),
                Some(e) if status == "attention" && reason.as_deref() == Some("error") => why(&e).into(),
                _ if blocked.is_some() && status == "ready" => "Can't publish yet".into(),
                _ if publishes && status == "ready" => "Ready to publish".into(),
                _ if publishes && status == "approved" => (if int_col(&r, "live")? == Some(1) { "Published" } else { "Approved, not live" }).into(),
                _ => label(&status, stage, reason.as_deref(), facts.ai_after, &meta),
            },
            status: match status.as_str() {
                "approved" | "translated" => "sent",
                "running" => "running",
                "attention" => "attention",
                "waiting" => "waiting",
                "ready" => "ready",
                _ => "queued",
            },
            stage,
            ai: facts.ai_after,
            classes: json_col(&r, "ai_classes_after"),
            words: facts.words,
            quality: facts.quality,
            shots: shots.get(&game_id).copied().unwrap_or(0),
            cover: covers.get(&game_id).map(|c| c.0.clone()),
            cover_full: covers.get(&game_id).map(|c| c.1.clone()),
            meta_ok,
            meta,
            clean: problem.is_none(),
            problem,
            blocked,
            flagged: flagged(&facts, l),
            edited: int_col(&r, "edited")?.unwrap_or(0) != 0,
            can_undo: int_col(&r, "can_undo")?.unwrap_or(0) != 0,
            deeper,
            fresh,
            added,
            suggested,
        });
    }
    Ok(rows)
}

/// The mark `ResearchTags` keeps, as (state, tags found). One under way for
/// longer than `minutes` was lost: `DescriptionDraft::researchingTags`.
fn deeper(mark: &Value, minutes: i64) -> (String, Vec<i64>) {
    let state = mark["state"].as_str().unwrap_or("");
    let at = mark["at"].as_str().and_then(|a| chrono::DateTime::parse_from_rfc3339(a).ok());
    if state == "running" && at.is_none_or(|a| chrono::Utc::now() - a.to_utc() >= chrono::TimeDelta::minutes(minutes)) {
        return ("failed".into(), vec![]);
    }
    (state.into(), crate::db::id_list(&mark["found"]))
}

/// Tags as (added, suggested): on the game or approved for it, then the
/// rest of the draft's suggestions. A removed one is neither, unless the game
/// has it anyway.
fn chips(on_game: &[(i64, String)], meta_tags: &Value) -> (Vec<Chip>, Vec<Chip>) {
    let mut added: Vec<Chip> = on_game.iter().map(|(id, n)| Chip { id: *id, name: n.clone(), on_game: true }).collect();
    let mut suggested = vec![];
    let mut seen: HashSet<i64> = on_game.iter().map(|(id, _)| *id).collect();
    for t in meta_tags.as_array().into_iter().flatten() {
        let Some(id) = as_int(&t["id"]) else { continue };
        if truthy(&t["removed"]) || !seen.insert(id) {
            continue;
        }
        let chip = Chip { id, name: t["name"].as_str().unwrap_or("?").to_string(), on_game: false };
        if truthy(&t["approved"]) { added.push(chip) } else { suggested.push(chip) }
    }
    (added, suggested)
}

/// The Status column, in Danny's words from the mockup where it has them.
fn label(status: &str, stage: i64, reason: Option<&str>, ai: Option<i64>, meta: &str) -> String {
    match status {
        "ready" => "Ready to send".into(),
        "approved" | "translated" => "Sent to game approval".into(),
        "running" => ["Researching", "Writing", "Humanising", "Checking AI score"][stage as usize].into(),
        "waiting" => "Paused in Content Writer".into(),
        "attention" => match reason {
            Some("high_ai") => format!("Still scores {}% AI", ai.unwrap_or(0)),
            Some("meta") => format!("Meta: {}", meta.to_lowercase()),
            Some("refused") => "Refused by the AI".into(),
            Some("rewrite") => "Proofread changed too much".into(),
            Some("reverted") => "Final check undone".into(),
            _ => "Something went wrong".into(),
        },
        _ => "Queued".into(),
    }
}

/// A failure in a few words for the Status column. View has the message itself.
fn why(error: &str) -> &'static str {
    let e = error.to_lowercase();
    let has = |parts: &[&str]| parts.iter().any(|p| e.contains(p));
    if has(&["word count must be", "must be over 50 words"]) {
        // Nearly always a game the research found little about.
        "Text too short"
    } else if has(&["no description in"]) {
        "No text from the AI"
    } else if has(&["stream ended", "timed out", "timeout"]) {
        "AI answer cut off"
    } else if has(&["rate_limit", "rate limit", " 429"]) {
        "AI service was busy"
    } else {
        "Something went wrong"
    }
}

#[cfg(test)]
mod why_tests {
    use super::why;

    #[test]
    fn a_failure_is_named_in_a_few_words() {
        for (error, short) in [
            (r#"Phrasly error 400: {"error":"Word count must be between 20 and 5,000 words."}"#, "Text too short"),
            (r#"phrasly answered HTTP 400: {"error":"Text must be over 50 words and cannot exceed 15,000 characters."}"#, "Text too short"),
            ("No description in the OpenAI answer.", "No text from the AI"),
            ("OpenAI stream ended before the answer was complete.", "AI answer cut off"),
            ("OpenAI error 429: rate_limit_exceeded", "AI service was busy"),
            ("Phrasly error 500: x", "Something went wrong"),
        ] {
            assert_eq!(why(error), short, "{error}");
        }
    }
}

/// One draft's words, for the pop-up and View.
#[derive(Debug, Serialize)]
pub struct Words {
    pub text: String,
    pub meta_title: String,
    pub meta_description: String,
    pub error: Option<String>,
}

pub async fn words(db: &Pool, id: i64) -> Result<Option<Words>> {
    let Some(r) = sqlx::query("SELECT COALESCE(NULLIF(final_text, ''), text_step1, '') AS body, meta_title, meta_description, error FROM description_drafts WHERE id = ?")
        .bind(id)
        .fetch_optional(db)
        .await?
    else {
        return Ok(None);
    };
    Ok(Some(Words {
        text: r.try_get("body")?,
        meta_title: r.try_get::<Option<String>, _>("meta_title")?.unwrap_or_default(),
        meta_description: r.try_get::<Option<String>, _>("meta_description")?.unwrap_or_default(),
        error: r.try_get("error")?,
    }))
}

#[derive(Debug, Serialize)]
pub struct Shot {
    pub thumb: String,
    pub full: String,
}

/// A draft's screenshots, in the game page's order.
pub async fn screenshots(db: &Pool, cfg: &crate::config::Config, id: i64) -> Result<Vec<Shot>> {
    let mut out = vec![];
    for r in sqlx::query(
        "SELECT m.id, m.disk, m.file_name, COALESCE(JSON_VALUE(m.generated_conversions, '$.thumb'), '') AS thumb
         FROM media m JOIN description_drafts d ON d.game_id = m.model_id
         WHERE d.id = ? AND m.model_type = ? AND m.collection_name = 'screenshots' ORDER BY m.order_column, m.id",
    )
    .bind(id)
    .bind(GAME)
    .fetch_all(db)
    .await?
    {
        let (mid, on, file) = (int_col(&r, "id")?.unwrap_or(0), r.try_get::<String, _>("disk")?, r.try_get::<String, _>("file_name")?);
        let thumb = matches!(r.try_get::<String, _>("thumb")?.as_str(), "1" | "true");
        if let (Some(thumb), Some(full)) = (media_url(cfg.media_base(&on), mid, &file, thumb), media_url(cfg.media_base(&on), mid, &file, false)) {
            out.push(Shot { thumb, full });
        }
    }
    Ok(out)
}
