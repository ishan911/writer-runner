//! A batch from the page: starting it in parts, and how far it is.
//!
//! Laravel opens a batch whole and starts as many games per call as there are
//! slots (`Actions\PageBatch`); `fill` makes those calls. What is left to start
//! is in the database, so a restart half-way goes on with it (`resume`).

use super::laravel::Laravel;
use crate::config::Config;
use crate::db::{Pool, int_col, now_sql};
use anyhow::Result;
use serde::Serialize;
use serde_json::json;
use sqlx::Row as _;
use std::sync::Arc;
use std::time::Duration;

/// How often a batch asks for its next games. A game takes a minute or two, so
/// a slot stands empty for little of that.
const ASK: Duration = Duration::from_secs(3);

/// Asks Laravel to start the next games, as slots free up, until none is left
/// (all started, or the batch stopped). A failed call is tried for as long as
/// the site is away: a repeated one never starts a game twice.
pub async fn fill(laravel: Arc<Laravel>, run: i64) {
    let mut failures = 0;
    loop {
        match laravel.post(0, &format!("/api/writer-page/runs/{run}/start"), json!({})).await {
            Ok(v) if v["remaining"].as_i64().unwrap_or(0) == 0 => return tracing::info!(run, "batch started"),
            Ok(_) => {
                failures = 0;
                tokio::time::sleep(ASK).await;
            }
            Err(e) => {
                failures += 1;
                tracing::warn!(run, failures, error = %format!("{e:#}"), "starting the batch failed");
                tokio::time::sleep(ASK * failures.min(20)).await;
            }
        }
    }
}

/// On start: batches a restart cut off before every game was handed over.
pub async fn resume(db: &Pool, laravel: Arc<Laravel>) -> Result<()> {
    let runs = sqlx::query(
        "SELECT DISTINCT r.id FROM writer_runs r JOIN writer_run_items i ON i.run_id = r.id JOIN description_drafts d ON d.id = i.draft_id
         WHERE r.source = 'page' AND r.status IN ('running', 'paused') AND i.status = 'queued' AND d.status <> 'running'",
    )
    .fetch_all(db)
    .await?;
    for r in runs {
        if let Some(run) = int_col(&r, "id")? {
            tokio::spawn(fill(laravel.clone(), run));
        }
    }
    Ok(())
}

/// The page's newest batch, for the progress bar.
#[derive(Debug, Serialize, PartialEq)]
pub struct Batch {
    pub id: i64,
    /// running, paused, cancelled or done.
    pub status: String,
    pub total: i64,
    pub done: i64,
    /// Ready or Needs attention: a text came out.
    pub written: i64,
    /// Drafts of it that are still going: after Stop, the stages being finished.
    pub busy: i64,
    /// Rough time to the end, from how long recent games took.
    pub left_ms: i64,
    /// Usual time of each stage, for the percentage on a row.
    pub typical: [i64; 4],
    /// The batch the page lists as "Latest batch": the last one Generate
    /// opened. This one (the bar) may be a regeneration's, which is not a list.
    pub view: Option<i64>,
}

/// writer_runs opened by Generate, and older ones (no kind): the page's lists.
pub const LISTED: &str = "(r.kind IS NULL OR r.kind <> 'regenerate')";

/// Used until a site has written something: research 75 s, the rest seconds
/// (measured 2026-12-19, bsfg spec/writer-runner.md).
const USUAL: [i64; 4] = [75_000, 10_000, 5_000, 12_000];

/// Time to the end. `games` are those not finished: the stage each is at and
/// how long it has been in it. The slowest of: all the work over the slots there
/// are, the lower caps of research and Phrasly, and the longest single game.
pub fn time_left(games: &[(usize, i64)], typical: [i64; 4], slots: i64, research: i64, phrasly: i64) -> i64 {
    let (mut work, mut longest, mut each) = (0, 0, [0; 4]);
    for &(stage, spent) in games {
        let mut own = 0;
        for (s, usual) in typical.iter().enumerate().skip(stage) {
            // A slow stage counts as nearly done, never as done.
            let ms = if s == stage { (usual - spent.max(0)).max(usual / 20) } else { *usual };
            own += ms;
            each[s] += ms;
        }
        work += own;
        longest = longest.max(own);
    }
    (work / slots.clamp(1, games.len().max(1) as i64)).max(each[0] / research.max(1)).max(each[2] / phrasly.max(1)).max(longest)
}

pub async fn current(db: &Pool, cfg: &Config) -> Result<Option<Batch>> {
    let Some(r) = sqlx::query("SELECT id, status, total FROM writer_runs WHERE source = 'page' ORDER BY id DESC LIMIT 1").fetch_optional(db).await? else {
        return Ok(None);
    };
    let id = int_col(&r, "id")?.unwrap_or(0);

    let mut typical = USUAL;
    // Its own numbers and the last batches': the models and prompts change.
    let t = sqlx::query(
        "SELECT CAST(AVG(ms_stage0) AS SIGNED) a, CAST(AVG(ms_stage1) AS SIGNED) b, CAST(AVG(ms_stage2) AS SIGNED) c, CAST(AVG(ms_stage3) AS SIGNED) d
         FROM (SELECT ms_stage0, ms_stage1, ms_stage2, ms_stage3 FROM writer_run_items WHERE ms_stage3 IS NOT NULL ORDER BY id DESC LIMIT 100) x",
    )
    .fetch_one(db)
    .await?;
    for (i, col) in ["a", "b", "c", "d"].iter().enumerate() {
        if let Some(ms) = int_col(&t, col)?.filter(|ms| *ms > 0) {
            typical[i] = ms;
        }
    }

    let (mut done, mut written, mut open) = (0, 0, vec![]);
    // A running item was last touched when its stage began (item_stage_started).
    let items = "SELECT status, stage, TIMESTAMPDIFF(SECOND, updated_at, ?) spent, COUNT(*) n FROM writer_run_items WHERE run_id = ? GROUP BY status, stage, spent";
    for i in sqlx::query(items).bind(now_sql()).bind(id).fetch_all(db).await? {
        let (status, n): (String, _) = (i.try_get("status")?, int_col(&i, "n")?.unwrap_or(0));
        match status.as_str() {
            "queued" | "running" => {
                // Not begun, a rewrite is at the stage it will start from.
                let spent = if status == "running" { int_col(&i, "spent")?.unwrap_or(0) * 1000 } else { 0 };
                let at = (int_col(&i, "stage")?.unwrap_or(0).clamp(0, 3) as usize, spent);
                open.extend((0..n).map(|_| at));
            }
            _ => {
                done += n;
                if status == "ready" || status == "attention" {
                    written += n;
                }
            }
        }
    }
    let cap = |k: &str, d: i64| cfg.int(&format!("description_writer.runner.caps.{k}"), d);
    // Audited: LISTED is a constant.
    let view = sqlx::query_scalar::<_, u64>(sqlx::AssertSqlSafe(format!("SELECT r.id FROM writer_runs r WHERE r.source = 'page' AND {LISTED} ORDER BY r.id DESC LIMIT 1")))
        .fetch_optional(db)
        .await?
        .map(|id| id as i64);
    Ok(Some(Batch {
        id,
        status: r.try_get("status")?,
        total: int_col(&r, "total")?.unwrap_or(0),
        done,
        written,
        busy: open.len() as i64,
        left_ms: time_left(&open, typical, cap("stages", 20), cap("research", 8), cap("phrasly", 5)),
        typical,
        view,
    }))
}
