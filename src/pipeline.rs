//! The four stages and the chain between them: ports of `Jobs\PipelineStep`
//! (handle, failed, attention, aiScore), `ResearchGame`, `WriteDraft`,
//! `HumanizeDraft`, `ProofreadDraft` and `Pipeline::advance`.
//!
//! The Activity and live-log wording is PHP's, word for word: Content
//! Writer's drawer, the Writer queue and Danny read it, and some of it is
//! matched on (spec/description-writer.md).

pub mod meta_again;
pub mod tag_text;
pub mod tags;

use crate::config::{Config, as_float, as_int, truthy};
use crate::db::{self, Draft, Pool};
use crate::php;
use crate::providers::detector::Detector;
use crate::providers::openai::{ChatOptions, OpenAi};
use crate::providers::phrasly::{self, Phrasly};
use crate::providers::{CallError, StageUsage};
use crate::redis::{LiveBuffer, Redis, partial_json_string};
use crate::web::laravel::Laravel;
use crate::writer::prompts::{self as p, Fragments};
use crate::writer::settings::Settings;
use crate::writer::{guard, meta, phrases, text};
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};

/// Everything a stage needs, shared by every task.
pub struct Ctx {
    pub cfg: Arc<Config>,
    pub db: Pool,
    pub redis: Redis,
    pub openai: OpenAi,
    pub phrasly: Phrasly,
    pub detector: Detector,
    pub caps: Caps,
    pub laravel: Arc<Laravel>,
    /// Told when a run is paused or stopped, so drafts waiting for a slot look
    /// again at once instead of when one frees up, minutes later.
    pub stops: watch::Sender<()>,
}

/// Concurrency caps. `stages` bounds the drafts in flight; the others bound
/// the calls each provider sees, so a burst of humanize stages waits for
/// Phrasly instead of tripping its rate limit.
pub struct Caps {
    pub stages: Arc<Semaphore>,
    pub openai: Arc<Semaphore>,
    /// Web searches, stage 0's and "Research deeper"'s, within openai's. Far
    /// fewer: each uses some 350,000 of the tokens allowed per minute, as every
    /// search in it sends all of it again (measured 2026-12-21).
    pub research: Arc<Semaphore>,
    /// "Research deeper", within openai's.
    pub tags: Arc<Semaphore>,
    pub phrasly: Arc<Semaphore>,
    pub detector: Arc<Semaphore>,
}

impl Caps {
    pub fn from_config(cfg: &Config) -> Self {
        let cap = |k: &str, d: i64| cfg.int(&format!("description_writer.runner.caps.{k}"), d).max(1) as usize;
        Self {
            stages: Arc::new(Semaphore::new(cap("stages", 50))),
            openai: Arc::new(Semaphore::new(cap("openai", 50))),
            research: Arc::new(Semaphore::new(cap("research", 8))),
            tags: Arc::new(Semaphore::new(cap("tags", 8))),
            phrasly: Arc::new(Semaphore::new(cap("phrasly", 10))),
            detector: Arc::new(Semaphore::new(cap("detector", 10))),
        }
    }

    /// A connected site's: its own number of drafts, and the same places at each
    /// provider it uses with the home site's key. A rate limit is per key, so
    /// two sites with 20 each would send 40.
    pub fn beside(cfg: &Config, home: &Caps, home_cfg: &Config) -> Self {
        let same = |k: &str| cfg.get(k) == home_cfg.get(k);
        let mut caps = Self::from_config(cfg);
        if same("description_writer.openai.key") {
            (caps.openai, caps.research, caps.tags) = (home.openai.clone(), home.research.clone(), home.tags.clone());
        }
        if same("description_writer.humanizer.phrasly.key") {
            caps.phrasly = home.phrasly.clone();
        }
        if same("ai_detection.driver") && same("ai_detection.drivers") {
            caps.detector = home.detector.clone();
        }
        caps
    }
}

/// How a stage that did not fail ends.
enum Outcome {
    /// `Pipeline::advance`: the next stage in auto mode, Waiting in manual.
    Advance,
    /// Stage 3: the draft's final status (ready / attention).
    End(&'static str),
}

/// Why a stage stopped. `Refused` is a content-policy refusal (never retried);
/// `Failed` carries the PHP class name PipelineStep::failed() writes.
#[derive(Debug)]
enum StageError {
    Refused(String),
    Failed(&'static str, String),
    /// The draft was reset, cancelled or rerun while this stage ran (db::Lost).
    Lost,
}

impl From<CallError> for StageError {
    fn from(e: CallError) -> Self {
        match e {
            CallError::Refused(m) => StageError::Refused(m),
            CallError::Service(m) => StageError::Failed("ServiceException", m),
        }
    }
}

impl From<anyhow::Error> for StageError {
    fn from(e: anyhow::Error) -> Self {
        if lost(&e) {
            return StageError::Lost;
        }
        let class = if e.downcast_ref::<sqlx::Error>().is_some() { "QueryException" } else { "RuntimeException" };
        StageError::Failed(class, format!("{e:#}"))
    }
}

fn lost(e: &anyhow::Error) -> bool {
    e.downcast_ref::<db::Lost>().is_some()
}

fn service(msg: &str) -> StageError {
    StageError::Failed("ServiceException", msg.to_string())
}

/// A connected site never writes with the home site's words, so it needs its own.
/// It checks that itself before a batch; this is for a prompt that went missing since.
fn no_prompt(ctx: &Ctx, s: &Settings, stage: i64) -> bool {
    let needs: &[&str] = match stage {
        0 => &["research"],
        1 => &["main", "meta_title"],
        3 => &["final", "rating"],
        _ => &[],
    };
    ctx.cfg.is_connected() && needs.iter().any(|k| php::trim(&s.prompt(k)).is_empty())
}

/// The live buffer of one stage, written by a task of its own so a stream's
/// callback (sync) can feed it without waiting on Redis.
struct Live {
    tx: Option<mpsc::UnboundedSender<LiveMsg>>,
    task: tokio::task::JoinHandle<()>,
}

enum LiveMsg {
    Put(String),
    Log(String),
    Flush,
}

impl Live {
    fn start(mut buf: LiveBuffer) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            while let Some(m) = rx.recv().await {
                match m {
                    LiveMsg::Put(t) => buf.put(&t).await,
                    LiveMsg::Log(l) => buf.log(&l).await,
                    LiveMsg::Flush => buf.flush().await,
                }
            }
        });
        Self { tx: Some(tx), task }
    }
    fn sender(&self) -> mpsc::UnboundedSender<LiveMsg> {
        self.tx.clone().expect("live open")
    }
    fn put(&self, t: impl Into<String>) {
        let _ = self.sender().send(LiveMsg::Put(t.into()));
    }
    fn log(&self, l: impl Into<String>) {
        let _ = self.sender().send(LiveMsg::Log(l.into()));
    }
    fn flush(&self) {
        let _ = self.sender().send(LiveMsg::Flush);
    }
    /// Waits for every line to be written, so the next stage's entries land after.
    async fn close(mut self) {
        self.tx.take();
        let _ = self.task.await;
    }
}

/// Runs a command's stage, then, in auto mode, the stages after it in the
/// same task (the chain), until the draft is Ready, Waiting or needs
/// attention. A stage whose draft is no longer Running on it is skipped, as
/// `PipelineStep::handle` does for a stale job. `single` runs one stage and
/// leaves the draft Waiting, as manual mode does (`--once`).
pub async fn run(ctx: &Ctx, draft_id: i64, mut stage: i64, mut fresh: bool, run_id: Option<i64>, single: bool) {
    loop {
        match run_one(ctx, draft_id, stage, fresh, run_id, single).await {
            Ok(Some(next)) => {
                stage = next;
                fresh = false;
            }
            Ok(None) => break,
            Err(e) => {
                tracing::error!(draft = draft_id, stage, error = %format!("{e:#}"), "stage crashed");
                break;
            }
        }
    }
    if let Some(run) = run_id {
        let _ = db::close_run_if_done(&ctx.db, run).await;
    }
}

/// A stage slot, or None when the draft's run was cancelled. A paused run
/// holds its drafts here without a slot. Asked before each stage, so neither
/// pausing nor stopping ever cuts a paid call.
///
/// The run is read again once the slot is ours: a big batch waits minutes for
/// one, and a run stopped meanwhile used to go on and pay for one stage of
/// every draft still waiting (found 2026-12-21, before any button could stop
/// a run).
///
/// Research waits for its own turn here too, before it takes a slot, so waiting
/// neither keeps a slot from the writing stages nor counts as research time.
async fn slot(ctx: &Ctx, run_id: Option<i64>, stage: i64) -> anyhow::Result<Option<Slot>> {
    let take = async || -> anyhow::Result<Slot> {
        let research = if stage == 0 { Some(ctx.caps.research.clone().acquire_owned().await?) } else { None };
        Ok((ctx.caps.stages.clone().acquire_owned().await?, research))
    };
    let Some(run) = run_id else { return Ok(Some(take().await?)) };
    // Before the first read of the status, so a stop in between is not missed.
    let mut stopped = ctx.stops.subscribe();
    loop {
        match db::run_status(&ctx.db, run).await?.as_deref() {
            Some("cancelled") => return Ok(None),
            Some("paused") => {
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            }
            _ => {}
        }
        let permit = tokio::select! {
            p = take() => p?,
            _ = stopped.changed() => continue,
        };
        // Paused or cancelled while it waited: the slot goes back (dropped)
        // and the loop above decides.
        if !matches!(db::run_status(&ctx.db, run).await?.as_deref(), Some("paused" | "cancelled")) {
            return Ok(Some(permit));
        }
    }
}

type Slot = (OwnedSemaphorePermit, Option<OwnedSemaphorePermit>);

/// `error` of a draft its run was stopped under; the page's label looks for it.
pub const CANCELLED: &str = "The run was cancelled.";

/// One stage. Ok(Some(next)) when the chain goes on.
async fn run_one(ctx: &Ctx, draft_id: i64, stage: i64, fresh: bool, run_id: Option<i64>, single: bool) -> anyhow::Result<Option<i64>> {
    let Some(_permit) = slot(ctx, run_id, stage).await? else {
        // The run was cancelled: the draft ends here, with no call made.
        if let Some(run) = run_id
            && still_running(ctx, draft_id, stage).await?
        {
            if stage == 0 {
                // Nothing was started, so nothing went wrong: back to "not
                // written", and Laravel's next batch may take the game again.
                db::activity(&ctx.db, draft_id, stage, "note", None, Some("Stopped before it started."), None).await;
                unless_lost(db::update_draft(&ctx.db, draft_id, stage, &[("status", json!("waiting")), ("stage_running", Value::Null)]).await)?;
            } else {
                db::activity(&ctx.db, draft_id, stage, "failed", None, Some(CANCELLED), None).await;
                unless_lost(attention(ctx, draft_id, stage, "error", Some(CANCELLED)).await)?;
            }
            db::item_stage_done(&ctx.db, run, draft_id, stage, 0, None, 0, Some(("cancelled", None))).await?;
        }
        return Ok(None);
    };

    let Some(draft) = db::load_draft(&ctx.db, draft_id).await? else { return Ok(None) };
    if draft.status != "running" || draft.stage_running != Some(stage) {
        tracing::info!(draft = draft_id, stage, status = %draft.status, running = ?draft.stage_running, "stale command, skipped");
        return Ok(None);
    }
    let settings = Settings::new(&ctx.cfg, db::settings(&ctx.db).await?);

    db::activity(&ctx.db, draft_id, stage, "started", None, None, None).await;
    let live = Live::start(ctx.redis.live(draft_id, stage));
    live.log("Started");
    if let Some(run) = run_id {
        db::item_stage_started(&ctx.db, run, draft_id, stage).await?;
    }

    let usage = StageUsage::default();
    let started = Instant::now();
    let result = match stage {
        _ if no_prompt(ctx, &settings, stage) => Err(service("This site has no prompt of its own for this step. Save one on the writer page.")),
        0 => research(ctx, &settings, &draft, &live, &usage).await,
        1 => write(ctx, &settings, &draft, &live, &usage).await,
        2 => humanize(ctx, &settings, &draft, &live, &usage, fresh).await,
        3 => proofread(ctx, &settings, &draft, &live, &usage).await,
        _ => Err(service(&format!("There is no stage {stage}."))),
    };
    let ms = started.elapsed().as_millis() as i64;
    let tokens = usage.tokens().map(|t| json!({"prompt": t.prompt, "cached": t.cached, "completion": t.completion}));
    let limited = usage.rate_limited.load(Ordering::Relaxed);

    let (next, end): (Option<i64>, Option<(&str, Option<String>)>) = match result {
        // Inside run() in PHP, so before this stage's "done".
        Ok(Outcome::Advance) => match advance(ctx, &draft, stage, single).await {
            Ok(next) => (next, if next.is_none() { Some(("waiting", None)) } else { None }),
            Err(e) if lost(&e) => return dropped(ctx, run_id, draft_id, stage, ms, tokens, limited, live).await,
            Err(e) => return Err(e),
        },
        Ok(Outcome::End(status)) => {
            // Laravel has the keyword list and the matcher. A suggestion only:
            // the text is finished and paid for whatever comes of it.
            if let Err(e) = ctx.laravel.report(&format!("/api/writer-page/drafts/{draft_id}/word-tags"), json!({})).await {
                tracing::warn!(draft = draft_id, error = %format!("{e:#}"), "no tags from words");
            }
            (None, Some((status, None)))
        }
        Err(StageError::Lost) => return dropped(ctx, run_id, draft_id, stage, ms, tokens, limited, live).await,
        Err(StageError::Refused(msg)) => {
            db::activity(&ctx.db, draft_id, stage, "failed", Some(ms), Some(&format!("Refused: {msg}")), tokens.clone()).await;
            live.flush();
            live.log("Failed: refused");
            live.close().await;
            unless_lost(attention(ctx, draft_id, stage, "refused", Some(&msg)).await)?;
            finish_item(ctx, run_id, draft_id, stage, ms, tokens, limited, Some(("attention", Some(msg)))).await;
            return Ok(None);
        }
        Err(StageError::Failed(class, msg)) => {
            // PipelineStep::failed(): no time, the class before the message.
            db::activity(&ctx.db, draft_id, stage, "failed", None, Some(&format!("{class}: {msg}")), tokens.clone()).await;
            live.flush();
            live.log(format!("Failed: {msg}"));
            live.close().await;
            unless_lost(attention(ctx, draft_id, stage, "error", Some(&msg)).await)?;
            finish_item(ctx, run_id, draft_id, stage, ms, tokens, limited, Some(("failed", Some(msg)))).await;
            return Ok(None);
        }
    };
    db::activity(&ctx.db, draft_id, stage, "done", Some(ms), None, tokens.clone()).await;
    live.flush();
    live.log("Done");
    live.close().await;
    finish_item(ctx, run_id, draft_id, stage, ms, tokens, limited, end.map(|(s, e)| (s, e))).await;
    Ok(next)
}

/// The stage finished, but the draft was reset, cancelled or rerun while it
/// ran (db::Lost): its result is not saved and the draft is left as that
/// action put it. The calls were made and paid for, so the time and tokens
/// still go to the activity log and the run's item.
#[allow(clippy::too_many_arguments)]
async fn dropped(ctx: &Ctx, run_id: Option<i64>, draft_id: i64, stage: i64, ms: i64, tokens: Option<Value>, limited: u32, live: Live) -> anyhow::Result<Option<i64>> {
    const MSG: &str = "The draft was reset or restarted while this stage ran; its result was not saved.";
    tracing::info!(draft = draft_id, stage, "draft taken while the stage ran: result dropped");
    db::activity(&ctx.db, draft_id, stage, "note", Some(ms), Some(MSG), tokens.clone()).await;
    live.flush();
    live.log("Stopped: the draft was reset");
    live.close().await;
    finish_item(ctx, run_id, draft_id, stage, ms, tokens, limited, Some(("cancelled", Some(MSG.to_string())))).await;
    Ok(None)
}

/// A failure's own write finding the draft already gone: the failure is
/// logged, and there is nothing left to mark.
fn unless_lost(r: anyhow::Result<()>) -> anyhow::Result<()> {
    match r {
        Err(e) if !lost(&e) => Err(e),
        _ => Ok(()),
    }
}

#[allow(clippy::too_many_arguments)]
async fn finish_item(ctx: &Ctx, run_id: Option<i64>, draft_id: i64, stage: i64, ms: i64, tokens: Option<Value>, limited: u32, end: Option<(&str, Option<String>)>) {
    let Some(run) = run_id else { return };
    let end = end.as_ref().map(|(s, e)| (*s, e.as_deref()));
    if let Err(e) = db::item_stage_done(&ctx.db, run, draft_id, stage, ms, tokens, limited, end).await {
        tracing::warn!(draft = draft_id, error = %e, "run item update failed");
    }
}

async fn still_running(ctx: &Ctx, draft_id: i64, stage: i64) -> anyhow::Result<bool> {
    Ok(db::load_draft(&ctx.db, draft_id).await?.is_some_and(|d| d.status == "running" && d.stage_running == Some(stage)))
}

/// `PipelineStep::attention`.
async fn attention(ctx: &Ctx, draft_id: i64, stage: i64, reason: &str, error: Option<&str>) -> anyhow::Result<()> {
    let error = error.filter(|e| !e.is_empty()).map(|e| Value::String(php::mb_prefix(e, 1000))).unwrap_or(Value::Null);
    db::update_draft(&ctx.db, draft_id, stage, &[("status", json!("attention")), ("attention_reason", json!(reason)), ("error", error), ("stage_running", Value::Null)]).await
}

/// `Pipeline::advance` + `dispatchStep` for the next stage: claimed here and
/// run by this task, not pushed back on the queue.
async fn advance(ctx: &Ctx, draft: &Draft, stage: i64, single: bool) -> anyhow::Result<Option<i64>> {
    if draft.mode == "auto" && stage < 3 && !single {
        let next = stage + 1;
        db::update_draft(&ctx.db, draft.id, stage, &[("stage_running", json!(next)), ("step", json!(next))]).await?;
        db::activity(&ctx.db, draft.id, next, "queued", None, None, None).await;
        return Ok(Some(next));
    }
    db::update_draft(&ctx.db, draft.id, stage, &[("status", json!("waiting")), ("stage_running", Value::Null)]).await?;
    Ok(None)
}

/// `Prompts::model('research')`: its own setting, or the writer's when empty.
fn research_model(s: &Settings) -> String {
    if truthy(s.get("research_model")) { s.string("research_model") } else { s.string("model") }
}

fn chat_options(s: &Settings) -> ChatOptions {
    ChatOptions { model: s.string("model"), json: false, reasoning_effort: s.string("reasoning_effort") }
}

// ---- stage 0 ---------------------------------------------------------------

/// PHP `(array) $v` on a decoded JSON value, as a list.
fn as_list(v: &Value) -> Vec<Value> {
    match v {
        Value::Null => vec![],
        Value::Array(a) => a.clone(),
        Value::Object(o) => o.values().cloned().collect(),
        v => vec![v.clone()],
    }
}

/// `$a ?? $b`: the value unless it is missing or null.
fn coalesce<'a>(a: &'a Value, b: &'a Value) -> &'a Value {
    if a.is_null() { b } else { a }
}

async fn research(ctx: &Ctx, s: &Settings, draft: &Draft, live: &Live, usage: &StageUsage) -> Result<Outcome, StageError> {
    let game = db::load_game(&ctx.db, draft.game_id).await?;
    let our_tags = db::tags(&ctx.db).await?;
    let selected = game.tag_ids.clone();
    let selected_names: Vec<String> = our_tags.iter().filter(|(_, id)| selected.contains(id)).map(|(n, _)| n.clone()).collect();
    let tag_names: Vec<String> = our_tags.iter().map(|(n, _)| n.clone()).collect();

    let f = Fragments(&ctx.cfg);
    let system = p::research_system(&f, s);
    let user = p::research_user(&game, &tag_names, &selected_names);
    let model = research_model(&s);

    let (mut searches, mut reads) = (0, 0);
    let tx = live.sender();
    let answer = {
        let _p = ctx.caps.openai.acquire().await.map_err(|e| service(&e.to_string()))?;
        ctx.openai
            .research(&model, &system, &user, usage, |line| {
                if line.starts_with("Searching:") {
                    searches += 1;
                } else {
                    reads += 1;
                }
                let _ = tx.send(LiveMsg::Log(line.to_string()));
            })
            .await
    };
    let answer = match answer {
        Ok(a) => {
            db::activity(&ctx.db, draft.id, 0, "note", None, Some(&format!("Research: {searches} searches, {reads} pages read")), None).await;
            a
        }
        Err(e) => {
            let msg = e.to_string();
            tracing::warn!(game = draft.game_id, error = %msg, "research failed");
            db::update_draft(&ctx.db, draft.id, 0, &[("research", json!({"error": php::mb_prefix(&msg, 500)})), ("step", json!(0))]).await?;
            db::activity(&ctx.db, draft.id, 0, "note", None, Some(&format!("Research failed, carrying on without it: {msg}")), None).await;
            // The prompt was sent even though the call failed.
            db::stamp_prompts(&ctx.db, draft.id, 0, &[("research", s.prompt_version("research"), &research_model(&s))]).await?;
            return Ok(Outcome::Advance);
        }
    };
    let research = research_fields(&answer, &our_tags, &selected, &ctx.cfg);
    db::update_draft(
        &ctx.db,
        draft.id,
        0,
        &[
            ("research", research.research),
            ("primary_tag_id", research.primary_id.map(Value::from).unwrap_or(Value::Null)),
            ("suggested_tag_ids", json!(research.confirmed)),
            ("check_tag_ids", json!(research.to_check)),
            ("step", json!(0)),
        ],
    )
    .await?;
    db::stamp_prompts(&ctx.db, draft.id, 0, &[("research", s.prompt_version("research"), &research_model(&s))]).await?;
    Ok(Outcome::Advance)
}

struct ResearchFields {
    research: Value,
    primary_id: Option<i64>,
    confirmed: Vec<i64>,
    to_check: Vec<i64>,
}

/// What ResearchGame keeps of the answer: exact tag names only
/// (case-insensitive), never a catch-all primary tag.
fn research_fields(answer: &Map<String, Value>, our_tags: &[(String, i64)], selected: &[i64], cfg: &Config) -> ResearchFields {
    let mut by_lower: Vec<(String, i64)> = vec![];
    for (name, id) in our_tags {
        let k = php::lower(php::trim(name));
        match by_lower.iter_mut().find(|(n, _)| *n == k) {
            Some(e) => e.1 = *id,
            None => by_lower.push((k, *id)),
        }
    }
    let id_of = |v: &Value| -> Option<i64> {
        let name = v.as_str()?;
        let k = php::lower(php::trim(name));
        by_lower.iter().find(|(n, _)| *n == k).map(|(_, id)| *id)
    };
    let ids = |v: &Value| -> Vec<i64> {
        let mut out = vec![];
        for x in as_list(v) {
            if let Some(id) = id_of(&x).filter(|id| *id != 0 && !selected.contains(id)) {
                if !out.contains(&id) {
                    out.push(id);
                }
            }
        }
        out
    };
    let get = |k: &str| answer.get(k).unwrap_or(&Value::Null);
    let confirmed = ids(coalesce(get("tags_confirmed"), get("suggested_tags")));
    let to_check: Vec<i64> = ids(get("tags_to_check")).into_iter().filter(|id| !confirmed.contains(id)).collect();

    let never: Vec<String> = as_list(cfg.get("description_writer.primary_tag_never")).iter().filter_map(|v| v.as_str().map(php::lower)).collect();
    let primary_name = get("primary_tag").as_str().map(|s| php::trim(s).to_string());
    let primary_id = primary_name.as_ref().filter(|n| !never.contains(&php::lower(n))).and_then(|n| id_of(&Value::String(n.clone())));

    let strings = |v: &Value| -> Value { Value::Array(as_list(v).into_iter().filter(|x| x.as_str().is_some_and(|s| !php::trim(s).is_empty())).collect()) };
    let str_ = |v: &Value| -> Value {
        match v.as_str().map(php::trim) {
            Some(s) if !s.is_empty() => Value::String(s.to_string()),
            _ => Value::Null,
        }
    };
    let doubtful: Vec<Value> = as_list(get("existing_tags_doubtful"))
        .into_iter()
        .filter(|d| (d.is_object() || d.is_array()) && d["tag"].is_string() && id_of(&d["tag"]).is_some_and(|id| selected.contains(&id)))
        .map(|d| json!({"tag": php::trim(d["tag"].as_str().unwrap_or("")), "why": d["why"].as_str().unwrap_or("")}))
        .collect();

    let fields: Vec<(&str, Value)> = vec![
        ("found", Value::Bool(get("found") != &Value::Bool(false))),
        ("version", str_(get("version"))),
        ("status", str_(get("status"))),
        ("summary", str_(get("summary"))),
        ("facts", strings(get("facts"))),
        ("sources", strings(get("sources"))),
        ("unverified", strings(get("unverified"))),
        ("original_checked", strings(get("original_checked"))),
        ("primary_tag_reason", if primary_id.is_some() { str_(get("primary_tag_reason")) } else { Value::Null }),
        ("primary_tag_rejected", match (&primary_name, primary_id) {
            (Some(n), None) => Value::String(n.clone()),
            _ => Value::Null,
        }),
        ("existing_tags_doubtful", Value::Array(doubtful)),
        ("accuracy_notes", strings(get("accuracy_notes"))),
        ("at", Value::String(db::now_iso())),
    ];
    let research: Map<String, Value> = fields
        .into_iter()
        .filter(|(_, v)| !v.is_null() && v.as_array().is_none_or(|a| !a.is_empty()))
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    ResearchFields { research: Value::Object(research), primary_id, confirmed, to_check }
}

// ---- stage 1 ---------------------------------------------------------------

/// What stage 1 reads and sends, built in one place so `--prompts` shows
/// the exact bytes `write` sends.
pub struct Stage1Input {
    primary: Option<String>,
    game: p::GameData,
    facts: Value,
    original: Option<String>,
    on_game: Vec<i64>,
    our_tags: Vec<(String, i64)>,
    pub system: String,
    pub user: String,
}

pub async fn stage1_input(ctx: &Ctx, s: &Settings, draft: &Draft) -> anyhow::Result<Stage1Input> {
    let primary = db::primary_tag(&ctx.db, draft).await?;
    let game = db::load_game(&ctx.db, draft.game_id).await?;
    let facts = p::facts(&game, draft.research.as_ref(), primary.as_deref());
    // Snapshotted, not read live: Approve overwrites the game's text.
    let original = draft.original_text.clone().or_else(|| p::original(&game));
    let on_game = game.tag_ids.clone();
    let f95 = p::f95_description(&game);
    let our_tags = db::tags(&ctx.db).await?;
    let names: Vec<String> = our_tags.iter().map(|(n, _)| n.clone()).collect();
    let f = Fragments(&ctx.cfg);
    let system = p::stage1_system(&f, s, &names);
    let user = p::stage1_user(&f, s, &facts, original.as_deref(), f95.as_deref());
    Ok(Stage1Input { primary, game, facts, original, on_game, our_tags, system, user })
}

/// `--prompts`: stage 1's system and user messages for a draft, no call made.
pub async fn preview_stage1(ctx: &Ctx, draft_id: i64) -> anyhow::Result<Stage1Input> {
    let draft = db::load_draft(&ctx.db, draft_id).await?.ok_or_else(|| anyhow::anyhow!("no draft {draft_id}"))?;
    let s = Settings::new(&ctx.cfg, db::settings(&ctx.db).await?);
    stage1_input(ctx, &s, &draft).await
}

async fn write(ctx: &Ctx, s: &Settings, draft: &Draft, live: &Live, usage: &StageUsage) -> Result<Outcome, StageError> {
    let Stage1Input { primary, game, facts, original, on_game, our_tags, system, user } = stage1_input(ctx, s, draft).await?;
    let verified = facts["verified_facts"].as_array().map(Vec::len).unwrap_or(0);
    if p::research_said_not_found(draft.research.as_ref()) && verified > 0 {
        let msg = format!("Research marked the game as not found; its {verified} facts were sent to the writer anyway");
        db::activity(&ctx.db, draft.id, 1, "note", None, Some(&msg), None).await;
    }
    let tx = live.sender();
    let raw = {
        let _p = ctx.caps.openai.acquire().await.map_err(|e| service(&e.to_string()))?;
        let o = ChatOptions { json: true, ..chat_options(s) };
        ctx.openai
            .chat_stream(&system, &user, &o, usage, |so_far| {
                let _ = tx.send(LiveMsg::Put(partial_json_string(so_far, "description")));
            })
            .await?
    };
    let data = match serde_json::from_str::<Value>(&raw) {
        Ok(v @ (Value::Object(_) | Value::Array(_))) => v,
        _ => return Err(service("OpenAI did not return valid JSON.")),
    };
    let description = data["description"].as_str().map(php::trim).unwrap_or("").to_string();
    if description.is_empty() {
        return Err(service("No description in the OpenAI answer."));
    }
    let writer_tags = writer_tags(&data["tags"], &our_tags, &on_game);
    let meta_desc = match data["meta_description"].as_str() {
        Some(m) => trim_quotes(m),
        None => String::new(),
    };

    let (txt, swapped) = phrases::replace(&text::strip_markdown(&description), s, &ctx.cfg);
    if !swapped.is_empty() {
        db::activity(&ctx.db, draft.id, 1, "note", None, Some(&format!("Replaced banned wording: {}", swapped.join(", "))), None).await;
    }
    live.put(txt.clone());

    let max = ctx.cfg.int("game_review.meta_description_max", 160);
    let mut problem = if meta_desc.is_empty() {
        Some("No meta description in the answer.".to_string())
    } else {
        meta::length_problem(&meta_desc, s.int("meta_min", 120), max)
    };
    if problem.is_none() {
        let others = db::meta_others(&ctx.db, draft.id, draft.game_id).await?;
        problem = meta::uniqueness(&meta_desc, Some(&txt), &others, s.float("meta_similarity_max", 0.5), s.float("meta_vs_text_max", 0.15));
    }
    if let Some(pr) = &problem {
        db::activity(&ctx.db, draft.id, 1, "note", None, Some(&format!("Meta description: {pr}")), None).await;
    }
    let chips = tag_chips(ctx, &draft.suggested_tag_ids, &draft.check_tag_ids, &writer_tags, &on_game).await?;
    let hits = phrases::find(Some(&txt), s, &ctx.cfg);
    let title_max = ctx.cfg.int("game_review.meta_title_max", 55).max(1) as usize;
    let title = meta_title(ctx, s, draft, &game.name, primary.as_deref(), &chips, &txt, title_max, usage).await?;

    db::update_draft(
        &ctx.db,
        draft.id,
        1,
        &[
            ("text_step1", json!(txt)),
            ("meta_title", json!(title)),
            ("meta_description", if meta_desc.is_empty() { Value::Null } else { json!(meta_desc) }),
            ("meta_unique", json!(problem.is_none())),
            ("meta_tags", chips),
            ("rating_facts", facts),
            ("original_text", original.map(Value::String).unwrap_or(Value::Null)),
            ("primary_tag", primary.map(Value::String).unwrap_or(Value::Null)),
            ("banned_hits", if hits.is_empty() { Value::Null } else { json!(hits) }),
            ("step", json!(1)),
        ],
    )
    .await?;
    db::stamp_prompts(&ctx.db, draft.id, 1, &[("main", s.prompt_version("main"), &s.string("model"))]).await?;
    Ok(Outcome::Advance)
}

/// `Support\MetaTitle::write`: the title by the Meta title prompt, one small
/// call. Never no title and never a failed stage for it: an empty answer, one
/// over the ceiling, or a failed call falls back to the code title, with the
/// reason as a note. Tags in MetaTitle::tags' order: primary, research and
/// to-check chips, then the game's own by sorting.
#[allow(clippy::too_many_arguments)]
async fn meta_title(ctx: &Ctx, s: &Settings, draft: &Draft, name: &str, primary: Option<&str>, chips: &Value, txt: &str, max: usize, usage: &StageUsage) -> Result<String, StageError> {
    let mut tags: Vec<String> = vec![];
    let mut push = |n: &str| {
        if !n.is_empty() && !tags.iter().any(|t| php::lower(t) == php::lower(n)) {
            tags.push(n.to_string());
        }
    };
    if let Some(p) = primary {
        push(p);
    }
    for c in chips.as_array().into_iter().flatten() {
        if !truthy(&c["removed"]) && matches!(c["source"].as_str(), Some("research" | "check")) {
            push(c["name"].as_str().unwrap_or(""));
        }
    }
    for n in db::game_tag_names(&ctx.db, draft.game_id).await? {
        push(&n);
    }
    // `meta_title_avoid_tags` ("Visual Novel"): never in a title, the
    // fallback's included (research's primary is it nine times in ten).
    let avoid: Vec<String> = s.get("meta_title_avoid_tags").as_array().into_iter().flatten().filter_map(Value::as_str).map(php::lower).filter(|a| !a.is_empty()).collect();
    let usable = tags.iter().find(|t| !avoid.contains(&php::lower(t))).map(String::as_str);
    let fallback = meta::title(name, usable, max);
    // A config.json from before the Meta title prompt: no prompt, no call.
    if php::trim(&s.prompt("meta_title")).is_empty() {
        return Ok(fallback);
    }

    let answer = {
        let _p = ctx.caps.openai.acquire().await.map_err(|e| service(&e.to_string()))?;
        ctx.openai.chat(&p::meta_title_system(&Fragments(&ctx.cfg), s), &p::meta_title_user(name, primary, &tags, txt), &chat_options(s), usage).await
    };
    let note = match answer.map(|a| trim_quotes(&a)) {
        Ok(t) if t.is_empty() => "Meta title: the AI's was empty, so it was built by code.".to_string(),
        Ok(t) if t.chars().count() <= max && avoid.iter().any(|a| php::lower(&t).contains(a.as_str())) => "Meta title: the AI's was naming an avoided tag, so it was built by code.".to_string(),
        Ok(t) if t.chars().count() <= max => return Ok(t),
        Ok(t) => format!("Meta title: the AI's was {} characters, over {max}, so it was built by code.", t.chars().count()),
        Err(e) => format!("Meta title: the AI did not write one ({e}), so it was built by code."),
    };
    db::activity(&ctx.db, draft.id, 1, "note", None, Some(&note), None).await;
    Ok(fallback)
}

/// The meta description with surrounding whitespace and quotes trimmed
/// (`/^[\s"'“”]+|[\s"'“”]+$/u`).
fn trim_quotes(m: &str) -> String {
    m.trim_matches(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '“' | '”')).to_string()
}

/// Stage 1's tag names, exact (case-insensitive) and not already on the game.
fn writer_tags(tags: &Value, our_tags: &[(String, i64)], exclude: &[i64]) -> Vec<(i64, String)> {
    let mut by_lower: Vec<(String, i64, String)> = vec![];
    for (name, id) in our_tags {
        let k = php::lower(php::trim(name));
        match by_lower.iter_mut().find(|(n, _, _)| *n == k) {
            Some(e) => {
                e.1 = *id;
                e.2 = name.clone();
            }
            None => by_lower.push((k, *id, name.clone())),
        }
    }
    let mut out: Vec<(i64, String)> = vec![];
    for t in tags.as_array().into_iter().flatten() {
        let Some(name) = t.as_str() else { continue };
        let k = php::lower(php::trim(name));
        if let Some((_, id, n)) = by_lower.iter().find(|(x, _, _)| *x == k) {
            if !exclude.contains(id) && !out.iter().any(|(i, _)| i == id) {
                out.push((*id, n.clone()));
            }
        }
    }
    out
}

/// `TagChips::build`.
async fn tag_chips(ctx: &Ctx, research: &Value, check: &Value, writer: &[(i64, String)], on_game: &[i64]) -> anyhow::Result<Value> {
    let mut wanted: Vec<(i64, &str)> = vec![];
    let mut add = |id: i64, source: &'static str| {
        if id > 0 && !wanted.iter().any(|(i, _)| *i == id) && !on_game.contains(&id) {
            wanted.push((id, source));
        }
    };
    for v in as_list(research) {
        add(as_int(&v).unwrap_or(0), "research");
    }
    for v in as_list(check) {
        add(as_int(&v).unwrap_or(0), "check");
    }
    for (id, _) in writer {
        add(*id, "writer");
    }
    if wanted.is_empty() {
        return Ok(Value::Null);
    }
    let names = db::tag_names(&ctx.db, &wanted.iter().map(|(i, _)| *i).collect::<Vec<_>>()).await?;
    let chips: Vec<Value> = wanted
        .iter()
        .filter_map(|(id, source)| {
            let name = names.iter().find(|(i, _)| i == id)?.1.clone();
            Some(json!({"id": id, "name": name, "source": source, "approved": *source == "research", "removed": false}))
        })
        .collect();
    Ok(if chips.is_empty() { Value::Null } else { Value::Array(chips) })
}

// ---- stage 2 ---------------------------------------------------------------

async fn humanize(ctx: &Ctx, s: &Settings, draft: &Draft, live: &Live, usage: &StageUsage, fresh: bool) -> Result<Outcome, StageError> {
    let input = draft.text_step1.clone().unwrap_or_default();
    let opts = phrasly::Opts::from(s);
    live.log(format!("Phrasly ({})…", opts.describe()));
    let driver = ctx.cfg.str("description_writer.humanizer.driver").unwrap_or("phrasly").to_string();
    // Every Phrasly setting is in the key, as HumanizeDraft's.
    let kind = format!("humanize:{driver}:{}", opts.cache_tag());

    let cached = if fresh { None } else { ctx.redis.result_get(&kind, &input).await.and_then(|v| v.as_str().map(str::to_string)) };
    let txt = match cached {
        Some(t) => {
            db::activity(&ctx.db, draft.id, 2, "note", None, Some("Phrasly result reused (cached)"), None).await;
            t
        }
        None => {
            let t = match driver.as_str() {
                "fake" => fake_humanize(&input),
                "phrasly" => {
                    let _p = ctx.caps.phrasly.acquire().await.map_err(|e| service(&e.to_string()))?;
                    ctx.phrasly.humanize(&input, &opts, usage).await?
                }
                other => return Err(service(&format!("Humanizer driver {other} is not supported by the writer runner."))),
            };
            ctx.redis.result_put(&kind, &input, &Value::String(t.clone())).await;
            t
        }
    };
    live.put(txt.clone());
    let (ai, classes) = ai_score(ctx, draft.id, 2, &txt, usage).await?;
    live.log(format!("AI %: {ai}"));
    db::update_draft(&ctx.db, draft.id, 2, &[("text_step2", json!(txt)), ("ai_step2", json!(ai)), ("ai_classes_step2", classes), ("step", json!(2))]).await?;
    Ok(Outcome::Advance)
}

/// `FakeHumanizer`: str_ireplace, then str_replace.
fn fake_humanize(t: &str) -> String {
    let mut out = t.to_string();
    for (from, to) in [("immersive", "proper"), ("captivating", "good"), ("seamlessly", "nicely"), ("embark on", "go on"), ("journey", "trip")] {
        let re = regex::Regex::new(&format!("(?i){}", regex::escape(from))).unwrap();
        out = re.replace_all(&out, regex::NoExpand(to)).into_owned();
    }
    out.replace("different", "diffrent").replace("you're", "your")
}

/// `PipelineStep::aiScore` through `SiteAiDetector::score`: cached under
/// `detect2:<driver>` as `{score, classes}`.
async fn ai_score(ctx: &Ctx, draft_id: i64, stage: i64, txt: &str, usage: &StageUsage) -> Result<(i64, Value), StageError> {
    let (score, classes, cached) = detect(ctx, txt, usage).await?;
    if cached {
        db::activity(&ctx.db, draft_id, stage, "note", None, Some("AI % reused (cached)"), None).await;
    }
    Ok((score, classes))
}

/// The detector behind its cap, through the cache. Also the tag texts' (true: reused).
pub(crate) async fn detect(ctx: &Ctx, txt: &str, usage: &StageUsage) -> Result<(i64, Value, bool), CallError> {
    let kind = format!("detect2:{}", ctx.detector.name);
    if let Some(hit) = ctx.redis.result_get(&kind, txt).await.filter(|v| v.is_object()) {
        let score = as_float(&hit["score"]).unwrap_or(0.0) as i64;
        return Ok((score, hit["classes"].clone(), true));
    }
    let d = {
        let _p = ctx.caps.detector.acquire().await.map_err(|e| CallError::Service(e.to_string()))?;
        ctx.detector.detect(txt, usage).await?
    };
    let classes = d.classes.clone().unwrap_or(Value::Null);
    ctx.redis.result_put(&kind, txt, &json!({"score": d.score, "classes": classes})).await;
    Ok((d.score, classes, false))
}

// ---- stage 3 ---------------------------------------------------------------

async fn proofread(ctx: &Ctx, s: &Settings, draft: &Draft, live: &Live, usage: &StageUsage) -> Result<Outcome, StageError> {
    let v1 = draft.text_step1.clone().unwrap_or_default();
    let humanized = draft.text_step2.clone().unwrap_or_default();
    // `?? []`, and PHP's json_decode makes {} an empty array: both print "[]".
    let facts = match &draft.rating_facts {
        Value::Object(o) if !o.is_empty() => draft.rating_facts.clone(),
        Value::Array(a) if !a.is_empty() => draft.rating_facts.clone(),
        _ => json!([]),
    };
    let f = Fragments(&ctx.cfg);
    let tx = live.sender();
    let scrub = {
        let _p = ctx.caps.openai.acquire().await.map_err(|e| service(&e.to_string()))?;
        let answer = ctx
            .openai
            .chat_stream(&p::scrub_system(&f, s), &p::scrub_user(&f, &v1, &humanized, &facts), &chat_options(s), usage, |so_far| {
                let _ = tx.send(LiveMsg::Put(so_far.to_string()));
            })
            .await?;
        text::strip_markdown(&text::fence_strip(&answer))
    };

    let check = guard::compare(&humanized, &scrub, s.int("sentence_max_changed_words", 8), s.float("sentence_max_change_ratio", 0.4));
    db::activity(&ctx.db, draft.id, 3, "note", None, Some(&format!("Reworked {} of {} sentences", check.rewritten, check.total)), None).await;
    let rev = guard::restored(
        &v1,
        &humanized,
        &scrub,
        ctx.cfg.float("description_writer.scrub.revert_share", 0.6),
        ctx.cfg.int("description_writer.scrub.near_words", 3),
        ctx.cfg.float("description_writer.scrub.near_ratio", 0.2),
    );
    if rev.reverted {
        let msg = format!("Restored the ChatGPT wording in {} of {} sentences", rev.restored, rev.total);
        db::activity(&ctx.db, draft.id, 3, "note", None, Some(&msg), None).await;
    }
    let (final_text, swapped) = phrases::replace(&scrub, s, &ctx.cfg);
    if !swapped.is_empty() {
        db::activity(&ctx.db, draft.id, 3, "note", None, Some(&format!("Replaced banned wording: {}", swapped.join(", "))), None).await;
    }
    live.put(final_text.clone());
    let hits = phrases::find(Some(&final_text), s, &ctx.cfg);
    db::update_draft(
        &ctx.db,
        draft.id,
        3,
        &[
            ("text_step3", json!(final_text)),
            ("final_text", json!(final_text)),
            ("banned_hits", if hits.is_empty() { Value::Null } else { json!(hits) }),
            ("fixes", Value::Array(check.fixes)),
            ("sentences_rewritten", json!(check.rewritten)),
            ("step", json!(3)),
        ],
    )
    .await?;

    let rating = {
        let (system, user) = p::rating(&f, s, &facts, &final_text);
        let _p = ctx.caps.openai.acquire().await.map_err(|e| service(&e.to_string()))?;
        let data = ctx.openai.json(&system, &user, &chat_options(s), usage).await?;
        score(data.get("rating").unwrap_or(&Value::Null))?
    };
    let (ai, classes) = ai_score(ctx, draft.id, 3, &final_text, usage).await?;
    db::update_draft(&ctx.db, draft.id, 3, &[("rating_3", json!(rating)), ("ai_after", json!(ai)), ("ai_classes_after", classes)]).await?;
    live.log(format!("AI %: {ai}"));
    let model = s.string("model");
    db::stamp_prompts(&ctx.db, draft.id, 3, &[("final", s.prompt_version("final"), &model), ("rating", s.prompt_version("rating"), &model)]).await?;

    if ai > s.int("target_ai", 20) {
        attention(ctx, draft.id, 3, "high_ai", None).await?;
        return Ok(Outcome::End("attention"));
    }
    if !draft.meta_unique {
        attention(ctx, draft.id, 3, "meta", Some("The meta description failed its length or uniqueness check. Edit it, then approve.")).await?;
        return Ok(Outcome::End("attention"));
    }
    db::update_draft(&ctx.db, draft.id, 3, &[("status", json!("ready")), ("stage_running", Value::Null)]).await?;
    // Auto approve runs in Laravel (description-writer:auto-approve), which
    // owns ApproveDraft.
    Ok(Outcome::End("ready"))
}

/// `ContentGenerator::score`: 1 to 10, rounded half away from zero.
fn score(v: &Value) -> Result<i64, StageError> {
    let numeric = match v {
        Value::Number(_) => true,
        Value::String(s) => s.trim_start().parse::<f64>().is_ok() && !s.ends_with(char::is_whitespace),
        _ => false,
    };
    if !numeric {
        return Err(service("No rating in the OpenAI answer."));
    }
    Ok((as_float(v).unwrap_or(0.0).round() as i64).clamp(1, 10))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn cfg() -> Config {
        Config { raw: json!({"version": 1, "description_writer": {"primary_tag_never": ["Other", "Adult"]}}), path: PathBuf::new() }
    }

    fn tags() -> Vec<(String, i64)> {
        vec![("Romance".into(), 1), ("Sci Fi".into(), 2), ("Adult".into(), 3), ("Milf".into(), 4)]
    }

    #[test]
    fn research_keeps_exact_tags_only() {
        let answer = json!({
            "found": true,
            "tags_confirmed": ["romance", "Sci-Fi", "Milf", "Romance"],
            "tags_to_check": ["Romance", "Sci Fi"],
            "primary_tag": " Adult ",
            "facts": ["One.", " ", 3],
            "existing_tags_doubtful": [{"tag": "Milf", "why": "no"}, {"tag": "Romance"}],
            "summary": "  ",
        });
        let r = research_fields(answer.as_object().unwrap(), &tags(), &[4], &cfg());
        assert_eq!(r.confirmed, vec![1]);
        assert_eq!(r.to_check, vec![2]);
        assert_eq!(r.primary_id, None);
        let mut research = r.research.clone();
        research.as_object_mut().unwrap().remove("at");
        assert_eq!(
            research,
            json!({"found": true, "facts": ["One."], "primary_tag_rejected": "Adult", "existing_tags_doubtful": [{"tag": "Milf", "why": "no"}]})
        );
    }

    #[test]
    fn writer_tags_are_exact_and_new() {
        let got = writer_tags(&json!(["ROMANCE", "Sci-Fi", "milf", "Romance"]), &tags(), &[4]);
        assert_eq!(got, vec![(1, "Romance".to_string())]);
    }

    #[test]
    fn meta_quotes_are_trimmed() {
        assert_eq!(trim_quotes(" “A game about é.” "), "A game about é.");
    }

    #[test]
    fn rating_is_clamped_and_rounded() {
        assert_eq!(score(&json!(7.5)).unwrap(), 8);
        assert_eq!(score(&json!("12")).unwrap(), 10);
        assert!(score(&json!("high")).is_err());
    }

    #[test]
    fn fake_humanizer_matches_php() {
        assert_eq!(fake_humanize("An Immersive JOURNEY, you're different"), "An proper trip, your diffrent");
    }
}
