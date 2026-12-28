//! MySQL: the rows the stages read and write, in Laravel's tables.
//!
//! Eloquent behaviour that matters, reproduced by hand:
//! - `DescriptionDraft::booted`: finished_at is set when the status changes to
//!   Ready or Attention, cleared when it changes to Queued or Running, and
//!   left alone when the status does not change (isDirty).
//! - Times are written as UTC strings from here, never MySQL's NOW(): the
//!   session time zone is the server's, Laravel's is APP_TIMEZONE (UTC).
//! - SoftDeletes: a trashed tag or engine is invisible; a trashed game is not
//!   (the draft's game relation is withTrashed and unscoped).

use crate::config::Config;
use crate::writer::prompts::{F95Data, GameData};
use anyhow::{Context, Result};
use chrono::Utc;
use serde_json::{Map, Value};
use sqlx::mysql::{MySqlConnectOptions, MySqlPool, MySqlPoolOptions, MySqlRow};
use std::str::FromStr;
use sqlx::{AssertSqlSafe, MySql, Row};
use std::time::Duration;

pub type Pool = MySqlPool;

pub async fn connect(cfg: &Config, max: u32) -> Result<Pool> {
    // No session time_zone: sqlx sets +00:00 by default, Laravel sends none,
    // and TIMESTAMP columns (updated_at) convert through the session zone. With
    // +00:00 a UTC string written here read back in Laravel five hours early
    // (dev, 2026-12-19). The server's zone, as Laravel's, keeps them in step.
    // A connected site that sets a zone itself says so (jerkdolls: +00:00).
    let opts = MySqlConnectOptions::from_str(&cfg.mysql_url()?)?.timezone(cfg.str("database.time_zone").map(str::to_string));
    MySqlPoolOptions::new()
        .max_connections(max)
        .acquire_timeout(Duration::from_secs(30))
        .connect_with(opts)
        .await
        .context("connecting to MySQL")
}

/// Laravel's `now()` as a DATETIME string, UTC.
pub fn now_sql() -> String {
    Utc::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// `now()->toIso8601String()`.
pub fn now_iso() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%S+00:00").to_string()
}

/// A JSON column (LONGTEXT on MariaDB), decoded; NULL or bad JSON is null.
/// A column that is not text at all is an error, not a silent null.
pub fn json_col(row: &MySqlRow, col: &str) -> Value {
    match row.try_get::<Option<String>, _>(col) {
        Ok(Some(s)) => serde_json::from_str(&s).unwrap_or(Value::Null),
        Ok(None) => Value::Null,
        Err(e) => panic!("column {col} is not text: {e}"),
    }
}

/// An integer column of any MySQL width or signedness (ids are BIGINT
/// UNSIGNED, stage_running a TINYINT, …), None for NULL. Never `.ok()` on
/// these: a type mismatch read as NULL would make every command look stale.
pub fn int_col(row: &MySqlRow, col: &str) -> Result<Option<i64>> {
    if let Ok(v) = row.try_get::<Option<i64>, _>(col) {
        return Ok(v);
    }
    if let Ok(v) = row.try_get::<Option<u64>, _>(col) {
        return Ok(v.map(|x| x as i64));
    }
    if let Ok(v) = row.try_get::<Option<i32>, _>(col) {
        return Ok(v.map(i64::from));
    }
    if let Ok(v) = row.try_get::<Option<u32>, _>(col) {
        return Ok(v.map(i64::from));
    }
    if let Ok(v) = row.try_get::<Option<i16>, _>(col) {
        return Ok(v.map(i64::from));
    }
    if let Ok(v) = row.try_get::<Option<u16>, _>(col) {
        return Ok(v.map(i64::from));
    }
    if let Ok(v) = row.try_get::<Option<i8>, _>(col) {
        return Ok(v.map(i64::from));
    }
    if let Ok(v) = row.try_get::<Option<u8>, _>(col) {
        return Ok(v.map(i64::from));
    }
    if let Ok(v) = row.try_get::<Option<bool>, _>(col) {
        return Ok(v.map(i64::from));
    }
    anyhow::bail!("column {col} is not an integer")
}

fn ids(v: &Value) -> Vec<i64> {
    v.as_array().map(|a| a.iter().filter_map(crate::config::as_int).collect()).unwrap_or_default()
}

/// The columns of `description_drafts` a stage reads.
#[derive(Clone, Debug, Default)]
pub struct Draft {
    pub id: i64,
    pub game_id: i64,
    pub status: String,
    pub stage_running: Option<i64>,
    pub mode: String,
    pub research: Option<Value>,
    pub primary_tag_id: Option<i64>,
    pub suggested_tag_ids: Value,
    pub check_tag_ids: Value,
    pub original_text: Option<String>,
    pub text_step1: Option<String>,
    pub text_step2: Option<String>,
    pub rating_facts: Value,
    pub meta_unique: bool,
}

pub async fn load_draft(db: &Pool, id: i64) -> Result<Option<Draft>> {
    let row = sqlx::query(
        "SELECT id, game_id, status, stage_running, mode, research, primary_tag_id, suggested_tag_ids, check_tag_ids,
                original_text, text_step1, text_step2, rating_facts, meta_unique
         FROM description_drafts WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    let Some(r) = row else { return Ok(None) };
    Ok(Some(Draft {
        id: int_col(&r, "id")?.unwrap_or(0),
        game_id: int_col(&r, "game_id")?.unwrap_or(0),
        status: r.try_get("status")?,
        stage_running: int_col(&r, "stage_running")?,
        mode: r.try_get::<Option<String>, _>("mode")?.unwrap_or_else(|| "auto".into()),
        research: Some(json_col(&r, "research")).filter(|v| !v.is_null()),
        primary_tag_id: int_col(&r, "primary_tag_id")?,
        suggested_tag_ids: json_col(&r, "suggested_tag_ids"),
        check_tag_ids: json_col(&r, "check_tag_ids"),
        original_text: r.try_get("original_text")?,
        text_step1: r.try_get("text_step1")?,
        text_step2: r.try_get("text_step2")?,
        rating_facts: json_col(&r, "rating_facts"),
        meta_unique: int_col(&r, "meta_unique")?.unwrap_or(0) != 0,
    }))
}

/// What "Research deeper" reads of a draft.
#[derive(Debug, PartialEq)]
pub struct TagSearch {
    pub game_id: i64,
    pub text: String,
    pub research: Option<Value>,
    /// Tags it has as chips, taken, suggested or removed.
    pub chips: Vec<i64>,
}

/// None unless Laravel's mark is still on it (`Actions\ResearchTags`).
pub async fn tag_search(db: &Pool, id: i64) -> Result<Option<TagSearch>> {
    let row = sqlx::query(
        "SELECT game_id, COALESCE(NULLIF(final_text, ''), text_step1, '') AS body, research, meta_tags FROM description_drafts
         WHERE id = ? AND status NOT IN ('running', 'approved', 'translated') AND JSON_VALUE(tag_research, '$.state') = 'running'",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    let Some(r) = row else { return Ok(None) };
    Ok(Some(TagSearch {
        game_id: int_col(&r, "game_id")?.unwrap_or(0),
        text: r.try_get("body")?,
        research: Some(json_col(&r, "research")).filter(|v| !v.is_null()),
        chips: json_col(&r, "meta_tags").as_array().into_iter().flatten().filter_map(|t| crate::config::as_int(&t["id"])).collect(),
    }))
}

/// What "Regenerate meta" reads of a draft (pipeline::meta_again).
pub struct MetaDraft {
    pub status: String,
    /// Waiting in a batch that has not started it yet.
    pub queued: bool,
    pub text: String,
    pub chips: Value,
}

/// The newest text there is, trimmed as `save_meta` compares it.
const TEXT: &str = "TRIM(COALESCE(NULLIF(d.final_text, ''), d.text_step1, ''))";
const QUEUED: &str = "EXISTS (SELECT 1 FROM writer_run_items i JOIN writer_runs r ON r.id = i.run_id WHERE i.draft_id = d.id AND i.status = 'queued' AND r.status IN ('running', 'paused'))";

pub async fn meta_draft(db: &Pool, id: i64) -> Result<Option<MetaDraft>> {
    let sql = format!("SELECT d.status, {QUEUED} AS queued, {TEXT} AS body, d.meta_tags FROM description_drafts d WHERE d.id = ?");
    let Some(r) = sqlx::query(AssertSqlSafe(sql)).bind(id).fetch_optional(db).await? else { return Ok(None) };
    Ok(Some(MetaDraft { status: r.try_get("status")?, queued: int_col(&r, "queued")? == Some(1), text: r.try_get("body")?, chips: json_col(&r, "meta_tags") }))
}

/// A new title and description, only onto the text they describe. A draft held
/// back for its meta alone becomes Ready once that is good. False: it changed.
pub async fn save_meta(db: &Pool, id: i64, text: &str, title: &str, description: &str, unique: bool) -> Result<bool> {
    let sql = format!(
        "UPDATE description_drafts d SET d.meta_title = ?, d.meta_description = ?, d.meta_unique = ?,
            d.finished_at = IF(? AND d.status = 'attention' AND d.attention_reason = 'meta', ?, d.finished_at),
            d.status = IF(? AND d.status = 'attention' AND d.attention_reason = 'meta', 'ready', d.status),
            d.attention_reason = IF(? AND d.attention_reason = 'meta', NULL, d.attention_reason), d.updated_at = ?
         WHERE d.id = ? AND d.status NOT IN ('running', 'approved', 'translated') AND {TEXT} = BINARY ? AND NOT {QUEUED}"
    );
    let q = sqlx::query(AssertSqlSafe(sql)).bind(title).bind(description).bind(unique).bind(unique).bind(now_sql()).bind(unique).bind(unique).bind(now_sql());
    Ok(q.bind(id).bind(text).execute(db).await?.rows_affected() > 0)
}

/// The columns a stage may write. A whitelist, because the names are put in
/// the SQL text.
const WRITABLE: &[&str] = &[
    "status", "attention_reason", "error", "stage_running", "step", "research", "primary_tag_id", "suggested_tag_ids",
    "check_tag_ids", "text_step1", "text_step2", "text_step3", "final_text", "ai_step2", "ai_classes_step2", "ai_after",
    "ai_classes_after", "rating_3", "meta_title", "meta_description", "meta_unique", "meta_tags", "rating_facts",
    "original_text", "primary_tag", "banned_hits", "fixes", "sentences_rewritten",
];

/// The draft stopped being Running on the stage that tried to write it: reset
/// (Pipeline::resetStuck, or by hand), cancelled or rerun while the stage's
/// calls were under way. Typed, so the pipeline can tell it from a failure
/// and drop the stage's result instead of marking the draft failed.
#[derive(Debug)]
pub struct Lost {
    pub draft_id: i64,
    pub stage: i64,
}

impl std::fmt::Display for Lost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "draft {} is no longer running stage {}", self.draft_id, self.stage)
    }
}

impl std::error::Error for Lost {}

/// The ownership test every stage write carries. The start of a stage checks
/// it once (pipeline::run_one), but a stage runs for up to minutes: without it
/// in each write, a draft reset meanwhile was overwritten by the stage's text
/// and its next-stage claim, and sat Waiting with a stage still marked running
/// (dev, drafts 170 and 177, 2026-12-20).
const OWNED: &str = " WHERE id = ? AND status = 'running' AND stage_running = ?";

/// `$draft->update([...])` by the stage that owns the draft: Err(Lost) and
/// nothing written once the draft is no longer Running on `stage`. Arrays and
/// objects are stored as JSON (the `array` cast); the status change stamps
/// finished_at as `booted()` does.
pub async fn update_draft(db: &Pool, id: i64, stage: i64, fields: &[(&str, Value)]) -> Result<()> {
    let mut sql = String::from("UPDATE description_drafts SET ");
    let now = now_sql();
    let status = fields.iter().find(|(k, _)| *k == "status").and_then(|(_, v)| v.as_str());
    let mut sets: Vec<String> = vec![];
    // Before `status = ?`: MySQL assigns left to right, so a later reference
    // to status would read the new value.
    match status {
        Some("ready" | "attention") => sets.push("finished_at = IF(status <> ?, ?, finished_at)".into()),
        Some("queued" | "running") => sets.push("finished_at = IF(status <> ?, NULL, finished_at)".into()),
        _ => {}
    }
    for (k, _) in fields {
        anyhow::ensure!(WRITABLE.contains(k), "column {k} is not writable");
        sets.push(format!("`{k}` = ?"));
    }
    sets.push("updated_at = ?".into());
    sql.push_str(&sets.join(", "));
    sql.push_str(OWNED);

    // Audited: the column names are checked against WRITABLE above, every value is bound.
    let mut q = sqlx::query::<MySql>(AssertSqlSafe(sql));
    match status {
        Some(s @ ("ready" | "attention")) => q = q.bind(s.to_string()).bind(now.clone()),
        Some(s @ ("queued" | "running")) => q = q.bind(s.to_string()),
        _ => {}
    }
    for (_, v) in fields {
        q = bind_value(q, v);
    }
    let changed = q.bind(now).bind(id).bind(stage).execute(db).await?.rows_affected();
    // 0 is also what MySQL reports for a row matched but left as it was (no
    // CLIENT_FOUND_ROWS), possible when updated_at lands in the same second:
    // only a draft that no longer matches is lost.
    if changed == 0 && !owns(db, id, stage).await? {
        return Err(Lost { draft_id: id, stage }.into());
    }
    Ok(())
}

/// Whether the draft is still Running on `stage`.
pub async fn owns(db: &Pool, id: i64, stage: i64) -> Result<bool> {
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM description_drafts WHERE id = ? AND status = 'running' AND stage_running = ?")
        .bind(id)
        .bind(stage)
        .fetch_one(db)
        .await?;
    Ok(n > 0)
}

fn bind_value<'q>(q: sqlx::query::Query<'q, MySql, sqlx::mysql::MySqlArguments>, v: &Value) -> sqlx::query::Query<'q, MySql, sqlx::mysql::MySqlArguments> {
    match v {
        Value::Null => q.bind(None::<String>),
        Value::Bool(b) => q.bind(*b),
        Value::Number(n) if n.is_i64() => q.bind(n.as_i64()),
        Value::Number(n) => q.bind(n.as_f64()),
        Value::String(s) => q.bind(s.clone()),
        v => q.bind(v.to_string()),
    }
}

/// `Activity::record`: one entry appended, the newest KEEP kept. Under a row
/// lock, so a PHP write of the same column at the same moment waits instead
/// of being overwritten. Never fails a stage: an error is logged only.
pub async fn activity(db: &Pool, draft_id: i64, step: i64, event: &str, ms: Option<i64>, message: Option<&str>, tokens: Option<Value>) {
    let mut entry = Map::new();
    entry.insert("at".into(), Value::String(now_iso()));
    entry.insert("step".into(), step.into());
    entry.insert("event".into(), event.into());
    if let Some(ms) = ms {
        entry.insert("ms".into(), ms.into());
    }
    if let Some(m) = message {
        entry.insert("message".into(), crate::php::mb_prefix(m, 500).into());
    }
    if let Some(t) = tokens {
        entry.insert("tokens".into(), t);
    }
    tracing::info!(draft = draft_id, step, event, ms, message, "activity");
    if let Err(e) = append_activity(db, draft_id, Value::Object(entry)).await {
        tracing::warn!(draft = draft_id, error = %e, "activity append failed");
    }
}

pub const ACTIVITY_KEEP: usize = 40;

async fn append_activity(db: &Pool, draft_id: i64, entry: Value) -> Result<()> {
    let mut tx = db.begin().await?;
    let raw: Option<String> = sqlx::query_scalar("SELECT activity FROM description_drafts WHERE id = ? FOR UPDATE")
        .bind(draft_id)
        .fetch_optional(&mut *tx)
        .await?
        .flatten();
    let mut log = match raw.and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
        Some(Value::Array(a)) => a,
        _ => vec![],
    };
    log.push(entry);
    if log.len() > ACTIVITY_KEEP {
        log.drain(..log.len() - ACTIVITY_KEEP);
    }
    // saveQuietly(): no updated_at change, no events.
    sqlx::query("UPDATE description_drafts SET activity = ? WHERE id = ?")
        .bind(Value::Array(log).to_string())
        .bind(draft_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// `Prompts::stamp`: the version of each prompt key the stage sent.
pub async fn stamp_prompts(db: &Pool, draft_id: i64, stage: i64, stamps: &[(&str, i64, &str)]) -> Result<()> {
    // `Prompts::stamp`: each (key, version, model) merges into prompt_versions
    // and models, read under the row lock so two stages never drop each
    // other's keys. models says which OpenAI model wrote each part
    // (spec/description-writer.md "Models").
    let mut tx = db.begin().await?;
    // Owned, as update_draft: a reset clears the stamps of the stages it
    // undid (invalidateAfter), and a late stamp would put one back.
    let row = sqlx::query(AssertSqlSafe(format!("SELECT prompt_versions, models FROM description_drafts{OWNED} FOR UPDATE")))
        .bind(draft_id)
        .bind(stage)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(row) = row else {
        return Err(Lost { draft_id, stage }.into());
    };
    let decode = |col: &str| match json_col(&row, col) {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    let mut versions = decode("prompt_versions");
    let mut models = decode("models");
    for (k, v, m) in stamps {
        versions.insert((*k).to_string(), (*v).into());
        models.insert((*k).to_string(), Value::String((*m).to_string()));
    }
    sqlx::query("UPDATE description_drafts SET prompt_versions = ?, models = ? WHERE id = ?")
        .bind(Value::Object(versions).to_string())
        .bind(Value::Object(models).to_string())
        .bind(draft_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// `description_writer_settings`, decoded (`Settings::all`).
pub async fn settings(db: &Pool) -> Result<Map<String, Value>> {
    let rows = sqlx::query("SELECT `key`, `value` FROM description_writer_settings").fetch_all(db).await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let k: String = r.get("key");
            let v: Option<String> = r.get("value");
            (k, v.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null))
        })
        .collect())
}

/// Every tag, `Tag::query()->pluck('id', 'name')`: (name, id) in id order.
/// A repeated name keeps its first place and the later id, as a PHP array.
pub async fn tags(db: &Pool) -> Result<Vec<(String, i64)>> {
    let rows = sqlx::query("SELECT id, name FROM tags WHERE deleted_at IS NULL ORDER BY id").fetch_all(db).await?;
    let mut out: Vec<(String, i64)> = vec![];
    for r in rows {
        let name: String = r.get("name");
        let id = int_col(&r, "id")?.unwrap_or(0);
        match out.iter_mut().find(|(n, _)| *n == name) {
            Some(e) => e.1 = id,
            None => out.push((name, id)),
        }
    }
    Ok(out)
}

/// `Tag::query()->whereIn('id', …)->pluck('name', 'id')`.
pub async fn tag_names(db: &Pool, ids: &[i64]) -> Result<Vec<(i64, String)>> {
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let sql = format!("SELECT id, name FROM tags WHERE deleted_at IS NULL AND id IN ({})", vec!["?"; ids.len()].join(","));
    // Audited: only "?" placeholders are added; the ids are bound.
    let mut q = sqlx::query(AssertSqlSafe(sql));
    for id in ids {
        q = q.bind(id);
    }
    let mut out = vec![];
    for r in q.fetch_all(db).await? {
        out.push((int_col(&r, "id")?.unwrap_or(0), r.try_get("name")?));
    }
    Ok(out)
}

/// `$game->tags()->reorder('sorting')->pluck('name')`: the meta title call's
/// fallback order, most important first as far as anything records it.
pub async fn game_tag_names(db: &Pool, game_id: i64) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "select `name` from `tags` inner join `game_tag` on `tags`.`id` = `game_tag`.`tag_id` where `game_tag`.`game_id` = ? and `tags`.`deleted_at` is null order by `sorting` asc",
    )
    .bind(game_id)
    .fetch_all(db)
    .await?)
}

/// `PrimaryTag::for`: research's pick, else the game's most important tag.
pub async fn primary_tag(db: &Pool, draft: &Draft) -> Result<Option<String>> {
    if let Some(id) = draft.primary_tag_id {
        let name: Option<String> = sqlx::query_scalar("SELECT name FROM tags WHERE id = ? AND deleted_at IS NULL").bind(id).fetch_optional(db).await?;
        if name.is_some() {
            return Ok(name);
        }
    }
    // Eloquent's SQL, byte for byte (`$game->tags()->reorder('sorting')->value('name')`).
    // Most tags share sorting = 999, so the ORDER BY is a tie and MariaDB
    // returns whichever row its plan reaches first. A different column list or
    // join order picks another row (dev, draft 181: "Masturbation" against
    // PHP's "2D"), so the query is kept identical rather than "equivalent".
    let row = sqlx::query(
        "select `id`, `name`, `display_name`, `short_name`, `slug`, `sorting` from `tags` inner join `game_tag` on `tags`.`id` = `game_tag`.`tag_id` where `game_tag`.`game_id` = ? and `tags`.`deleted_at` is null order by `sorting` asc limit 1",
    )
    .bind(draft.game_id)
    .fetch_optional(db)
    .await?;
    Ok(match row {
        Some(r) => r.try_get("name")?,
        None => None,
    })
}

/// The game and what the prompts read from it (`$draft->game`, unscoped).
pub async fn load_game(db: &Pool, game_id: i64) -> Result<GameData> {
    let r = sqlx::query(
        "SELECT g.id, g.name, g.developer_name, g.developer_links, g.text,
                CAST(IF(e.deleted_at IS NULL, IF(e.slug = 'iframe', 'Html', e.name), NULL) AS CHAR) AS engine
         FROM games g LEFT JOIN engines e ON e.id = g.engine_id WHERE g.id = ?",
    )
    .bind(game_id)
    .fetch_one(db)
    .await
    .with_context(|| format!("game {game_id}"))?;
    let tag_rows = sqlx::query(
        "SELECT gt.tag_id FROM game_tag gt JOIN tags t ON t.id = gt.tag_id WHERE gt.game_id = ? AND t.deleted_at IS NULL ORDER BY t.name",
    )
    .bind(game_id)
    .fetch_all(db)
    .await?;
    let mut tag_ids = vec![];
    for r in tag_rows {
        tag_ids.push(int_col(&r, "tag_id")?.unwrap_or(0));
    }
    let f95 = sqlx::query("SELECT thread_url, version, tags, prefixes, developer, payload FROM f95_scraped_games WHERE game_id = ? ORDER BY id DESC LIMIT 1")
        .bind(game_id)
        .fetch_optional(db)
        .await?
        .map(|f| F95Data {
            thread_url: f.get("thread_url"),
            version: f.get("version"),
            tags: json_col(&f, "tags"),
            prefixes: json_col(&f, "prefixes"),
            developer: json_col(&f, "developer"),
            payload: json_col(&f, "payload"),
        });
    Ok(GameData {
        id: int_col(&r, "id")?.unwrap_or(0),
        name: r.get("name"),
        developer_name: r.try_get("developer_name")?,
        developer_links: json_col(&r, "developer_links"),
        text: json_col(&r, "text"),
        engine: r.try_get("engine")?,
        tag_ids,
        f95,
    })
}

/// `MetaBuilder::uniqueness`'s comparison set: every other draft's meta
/// description and every other game's English one.
pub async fn meta_others(db: &Pool, draft_id: i64, game_id: i64) -> Result<Vec<String>> {
    let mut out: Vec<String> = sqlx::query_scalar("SELECT meta_description FROM description_drafts WHERE meta_description IS NOT NULL AND id <> ?")
        .bind(draft_id)
        .fetch_all(db)
        .await?;
    let games: Vec<String> = sqlx::query_scalar("SELECT meta_description FROM games WHERE meta_description IS NOT NULL AND id <> ?")
        .bind(game_id)
        .fetch_all(db)
        .await?;
    out.extend(games.into_iter().filter_map(|raw| {
        serde_json::from_str::<Value>(&raw).ok().and_then(|v| v["en"].as_str().map(str::to_string)).filter(|s| !s.is_empty())
    }));
    Ok(out)
}

pub fn id_list(v: &Value) -> Vec<i64> {
    ids(v)
}

// ---- writer_runs / writer_run_items ------------------------------------

/// The open item of this draft in this run: what the UI shows per game.
pub async fn item_stage_started(db: &Pool, run_id: i64, draft_id: i64, stage: i64) -> Result<()> {
    sqlx::query(
        "UPDATE writer_run_items SET status = 'running', stage = ?, started_at = COALESCE(started_at, ?), updated_at = ?
         WHERE run_id = ? AND draft_id = ? AND status IN ('queued', 'running')",
    )
    .bind(stage)
    .bind(now_sql())
    .bind(now_sql())
    .bind(run_id)
    .bind(draft_id)
    .execute(db)
    .await?;
    Ok(())
}

/// A stage's time and counters on the item; `end` closes it with the
/// draft's outcome (ready, attention, waiting, failed, cancelled).
pub async fn item_stage_done(
    db: &Pool,
    run_id: i64,
    draft_id: i64,
    stage: i64,
    ms: i64,
    tokens: Option<Value>,
    rate_limited: u32,
    end: Option<(&str, Option<&str>)>,
) -> Result<()> {
    let col = format!("ms_stage{}", stage.clamp(0, 3));
    let mut sql = format!(
        "UPDATE writer_run_items SET `{col}` = ?, rate_limited = rate_limited + ?, tokens = JSON_SET(COALESCE(tokens, '{{}}'), ?, JSON_EXTRACT(?, '$')), updated_at = ?"
    );
    if end.is_some() {
        sql.push_str(", status = ?, error = ?, finished_at = ?");
    }
    sql.push_str(" WHERE run_id = ? AND draft_id = ? AND status IN ('queued', 'running')");
    // Audited: the column is ms_stage0..3 from a clamped integer; values are bound.
    let mut q = sqlx::query(AssertSqlSafe(sql))
        .bind(ms)
        .bind(rate_limited)
        .bind(format!("$.\"{stage}\""))
        .bind(tokens.map(|t| t.to_string()).unwrap_or_else(|| "null".into()))
        .bind(now_sql());
    if let Some((status, error)) = end {
        q = q.bind(status.to_string()).bind(error.map(|e| crate::php::mb_prefix(e, 1000))).bind(now_sql());
    }
    q.bind(run_id).bind(draft_id).execute(db).await?;
    Ok(())
}

/// A run with no open item left is done (unless it was cancelled).
pub async fn close_run_if_done(db: &Pool, run_id: i64) -> Result<()> {
    sqlx::query(
        "UPDATE writer_runs SET status = 'done', finished_at = ?, updated_at = ?
         WHERE id = ? AND status IN ('running', 'paused')
           AND NOT EXISTS (SELECT 1 FROM writer_run_items WHERE run_id = ? AND status IN ('queued', 'running'))",
    )
    .bind(now_sql())
    .bind(now_sql())
    .bind(run_id)
    .bind(run_id)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn run_status(db: &Pool, run_id: i64) -> Result<Option<String>> {
    Ok(sqlx::query_scalar("SELECT status FROM writer_runs WHERE id = ?").bind(run_id).fetch_optional(db).await?)
}

/// pause_run / resume_run / cancel_run. Only a run still open changes: a
/// done run cannot be resumed into running.
pub async fn set_run_status(db: &Pool, run_id: i64, status: &str) -> Result<u64> {
    let (from, finished): (&[&str], bool) = match status {
        "paused" => (&["running"], false),
        "running" => (&["paused"], false),
        "cancelled" => (&["running", "paused"], true),
        _ => anyhow::bail!("unknown run status {status}"),
    };
    let sql = format!(
        "UPDATE writer_runs SET status = ?, updated_at = ?{} WHERE id = ? AND status IN ({})",
        if finished { ", finished_at = ?" } else { "" },
        vec!["?"; from.len()].join(",")
    );
    // Audited: only placeholders are added; every value is bound.
    let mut q = sqlx::query(AssertSqlSafe(sql)).bind(status.to_string()).bind(now_sql());
    if finished {
        q = q.bind(now_sql());
    }
    q = q.bind(run_id);
    for f in from {
        q = q.bind(f.to_string());
    }
    Ok(q.execute(db).await?.rows_affected())
}

/// `Pipeline::claim`, for `--once --claim` on a test site: the same
/// conditional update, refused for a Running, Approved or Translated draft.
/// Not `invalidateAfter`: later stages' columns are left as they are.
pub async fn claim(db: &Pool, draft_id: i64, stage: i64) -> Result<()> {
    let won = sqlx::query(
        "UPDATE description_drafts SET status = 'running', stage_running = ?, step = ?, attention_reason = NULL, error = NULL,
                finished_at = NULL, reviewed_at = NULL, updated_at = ?
         WHERE id = ? AND status NOT IN ('running', 'approved', 'translated')",
    )
    .bind(stage)
    .bind(stage)
    .bind(now_sql())
    .bind(draft_id)
    .execute(db)
    .await?
    .rows_affected();
    anyhow::ensure!(won == 1, "draft {draft_id} is running, approved or missing: not claimed");
    Ok(())
}
