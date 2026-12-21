//! Stopping or pausing a run reaches the drafts still waiting for a slot: the
//! real pipeline against MariaDB and Redis, with a stand-in for Phrasly that
//! counts the paid calls. Like tests/ownership.rs, it runs only when told where:
//!   docker run -d --rm -p 33306:3306 -e MARIADB_ROOT_PASSWORD=t -e MARIADB_DATABASE=t mariadb:10.11
//!   docker run -d --rm -p 36379:6379 redis:7-alpine
//!   WR_TEST_MYSQL_URL=mysql://root:t@127.0.0.1:33306/t WR_TEST_REDIS_URL=redis://127.0.0.1:36379 cargo test --test stop

use serde_json::json;
use sqlx::Row;
use std::sync::Arc;
use std::time::Duration;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::any};
use writer_runner::config::Config;
use writer_runner::db::{self, Pool};
use writer_runner::pipeline::{self, Caps, Ctx};
use writer_runner::providers::{detector::Detector, openai::OpenAi, phrasly::Phrasly};
use writer_runner::redis::Redis;
use writer_runner::web::laravel::Laravel;

/// One slot, and a Phrasly that takes a second to refuse (400: no retry, so
/// one stage is one call). Its own database: ownership.rs makes a smaller
/// description_drafts.
async fn setup(name: &str) -> Option<(Arc<Ctx>, MockServer)> {
    let mysql = std::env::var("WR_TEST_MYSQL_URL").ok()?;
    let redis = std::env::var("WR_TEST_REDIS_URL").ok()?;
    let root = Pool::connect(&mysql).await.expect("mysql");
    for sql in [format!("DROP DATABASE IF EXISTS {name}"), format!("CREATE DATABASE {name}")] {
        sqlx::query(sqlx::AssertSqlSafe(sql)).execute(&root).await.unwrap();
    }
    let db = Pool::connect(&format!("{}/{name}", mysql.rsplit_once('/').unwrap().0)).await.unwrap();
    // The columns these paths touch, with the site's types.
    for sql in [
        "CREATE TABLE description_drafts (
            id BIGINT UNSIGNED PRIMARY KEY, game_id BIGINT UNSIGNED NOT NULL, status VARCHAR(20) NOT NULL, mode VARCHAR(10) NOT NULL DEFAULT 'auto',
            stage_running TINYINT UNSIGNED NULL, step TINYINT UNSIGNED NOT NULL DEFAULT 0, finished_at TIMESTAMP NULL, updated_at TIMESTAMP NULL,
            attention_reason VARCHAR(30) NULL, error TEXT NULL, activity LONGTEXT NULL, text_step1 LONGTEXT NULL, text_step2 LONGTEXT NULL,
            rating_facts LONGTEXT NULL, research LONGTEXT NULL, original_text TEXT NULL, primary_tag_id BIGINT UNSIGNED NULL,
            suggested_tag_ids LONGTEXT NULL, check_tag_ids LONGTEXT NULL, meta_unique TINYINT(1) NOT NULL DEFAULT 0)",
        "CREATE TABLE writer_runs (id BIGINT UNSIGNED PRIMARY KEY, status VARCHAR(16) NOT NULL, finished_at TIMESTAMP NULL, updated_at TIMESTAMP NULL)",
        "CREATE TABLE writer_run_items (
            id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY, run_id BIGINT UNSIGNED NOT NULL, draft_id BIGINT UNSIGNED NOT NULL, status VARCHAR(16) NOT NULL DEFAULT 'queued',
            stage TINYINT UNSIGNED NULL, ms_stage0 INT UNSIGNED NULL, ms_stage1 INT UNSIGNED NULL, ms_stage2 INT UNSIGNED NULL, ms_stage3 INT UNSIGNED NULL,
            tokens LONGTEXT NULL, rate_limited SMALLINT UNSIGNED NOT NULL DEFAULT 0, error TEXT NULL, started_at TIMESTAMP NULL, finished_at TIMESTAMP NULL, updated_at TIMESTAMP NULL)",
        "CREATE TABLE description_writer_settings (`key` VARCHAR(255) PRIMARY KEY, `value` LONGTEXT NULL)",
    ] {
        sqlx::query(sql).execute(&db).await.unwrap();
    }

    let phrasly = MockServer::start().await;
    Mock::given(any()).respond_with(ResponseTemplate::new(400).set_delay(Duration::from_secs(1))).mount(&phrasly).await;
    let cfg = Arc::new(Config {
        raw: json!({
            "redis": {"url": redis, "prefix": format!("{name}:")},
            "description_writer": {
                "defaults": {"phrasly_mode": "strong"},
                "humanizer": {"driver": "phrasly", "phrasly": {"url": phrasly.uri(), "key": "k"}},
                "runner": {"caps": {"stages": 1}},
            },
        }),
        path: "test".into(),
    });
    let http = reqwest::Client::new();
    let ctx = Ctx {
        db,
        redis: Redis::connect(&cfg).await.expect("redis"),
        openai: OpenAi::new(http.clone(), &cfg),
        phrasly: Phrasly::new(http.clone(), &cfg),
        detector: Detector::new(http.clone(), &cfg),
        laravel: Arc::new(Laravel::new(http, &cfg)),
        stops: tokio::sync::watch::Sender::new(()),
        caps: Caps::from_config(&cfg),
        cfg,
    };
    Some((Arc::new(ctx), phrasly))
}

/// A run with these drafts claimed on stage 2, as Laravel leaves them.
async fn run_of(ctx: &Ctx, run: i64, drafts: &[i64]) {
    sqlx::query("INSERT INTO writer_runs (id, status) VALUES (?, 'running')").bind(run).execute(&ctx.db).await.unwrap();
    for d in drafts {
        // A text of its own: a repeated one is answered from the result cache.
        sqlx::query("INSERT INTO description_drafts (id, game_id, status, stage_running, text_step1) VALUES (?, ?, 'running', 2, ?)")
            .bind(d).bind(d).bind(format!("text {run} {d}")).execute(&ctx.db).await.unwrap();
        sqlx::query("INSERT INTO writer_run_items (run_id, draft_id) VALUES (?, ?)").bind(run).bind(d).execute(&ctx.db).await.unwrap();
    }
}

fn start(ctx: &Arc<Ctx>, run: i64, draft: i64) -> tokio::task::JoinHandle<()> {
    let ctx = ctx.clone();
    tokio::spawn(async move { pipeline::run(&ctx, draft, 2, false, Some(run), false).await })
}

async fn calls(p: &MockServer) -> usize {
    p.received_requests().await.unwrap().len()
}

async fn first_call(p: &MockServer) {
    for _ in 0..100 {
        if calls(p).await == 1 {
            // Long enough for the others to be queued on the slot.
            return tokio::time::sleep(Duration::from_millis(300)).await;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no call was made");
}

async fn draft(ctx: &Ctx, id: i64) -> (String, String) {
    let r = sqlx::query("SELECT status, COALESCE(error, '') e FROM description_drafts WHERE id = ?").bind(id).fetch_one(&ctx.db).await.unwrap();
    (r.get("status"), r.get("e"))
}

#[tokio::test]
async fn a_stopped_run_pays_for_nothing_more() {
    let Some((ctx, phrasly)) = setup("wr_stop").await else { return };
    run_of(&ctx, 1, &[1, 2, 3]).await;
    let first = start(&ctx, 1, 1);
    first_call(&phrasly).await;
    let waiting = [start(&ctx, 1, 2), start(&ctx, 1, 3)];
    tokio::time::sleep(Duration::from_millis(200)).await;

    assert_eq!(db::set_run_status(&ctx.db, 1, "cancelled").await.unwrap(), 1);
    first.await.unwrap();
    for w in waiting {
        w.await.unwrap();
    }

    assert_eq!(calls(&phrasly).await, 1, "only the call already under way");
    assert!(draft(&ctx, 1).await.1.contains("Phrasly error 400"), "it finished on its own terms");
    for id in [2, 3] {
        assert_eq!(draft(&ctx, id).await, ("attention".into(), "The run was cancelled.".into()));
    }
    let items: Vec<String> = sqlx::query_scalar("SELECT status FROM writer_run_items ORDER BY draft_id").fetch_all(&ctx.db).await.unwrap();
    assert_eq!(items, ["failed", "cancelled", "cancelled"]);
    assert_eq!(ctx.caps.stages.available_permits(), 1, "the slot is free again");
}

#[tokio::test]
async fn a_paused_run_gives_its_slot_to_another() {
    let Some((ctx, phrasly)) = setup("wr_pause").await else { return };
    run_of(&ctx, 1, &[1, 2]).await;
    run_of(&ctx, 2, &[3]).await;
    let first = start(&ctx, 1, 1);
    first_call(&phrasly).await;
    let paused = start(&ctx, 1, 2);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let other = start(&ctx, 2, 3);

    db::set_run_status(&ctx.db, 1, "paused").await.unwrap();
    first.await.unwrap();
    other.await.unwrap();

    assert_eq!(calls(&phrasly).await, 2, "the paused draft made no call");
    assert_eq!(draft(&ctx, 2).await.0, "running", "still waiting, not ended");
    db::set_run_status(&ctx.db, 1, "running").await.unwrap();
    paused.await.unwrap();
    assert_eq!(calls(&phrasly).await, 3, "and it goes on when the run does");
}

#[tokio::test]
async fn a_stopped_run_lets_its_waiting_games_go_at_once() {
    let Some((ctx, phrasly)) = setup("wr_stop_now").await else { return };
    run_of(&ctx, 1, &[1, 2, 3]).await;
    // Never started: still on research. Draft 3 has a finished stage behind it.
    sqlx::query("UPDATE description_drafts SET stage_running = 0 WHERE id = 2").execute(&ctx.db).await.unwrap();
    let first = start(&ctx, 1, 1);
    first_call(&phrasly).await;
    let c = ctx.clone();
    let two = tokio::spawn(async move { pipeline::run(&c, 2, 0, false, Some(1), false).await });
    let three = start(&ctx, 1, 3);
    tokio::time::sleep(Duration::from_millis(100)).await;

    db::set_run_status(&ctx.db, 1, "cancelled").await.unwrap();
    ctx.stops.send_replace(());
    // The first game still holds the only slot.
    two.await.unwrap();
    three.await.unwrap();
    assert!(!first.is_finished(), "they did not wait for its call");

    assert_eq!(draft(&ctx, 2).await, ("waiting".into(), "".into()), "not written, and nothing wrong with it");
    assert_eq!(draft(&ctx, 3).await.0, "attention");
    first.await.unwrap();
    assert_eq!(calls(&phrasly).await, 1);
}

#[tokio::test]
async fn a_game_waiting_for_research_keeps_no_slot_and_hears_stop() {
    let Some((ctx, phrasly)) = setup("wr_research").await else { return };
    let busy = ctx.caps.research.clone().acquire_many_owned(ctx.caps.research.available_permits() as u32).await.unwrap();
    run_of(&ctx, 1, &[1, 2]).await;
    sqlx::query("UPDATE description_drafts SET stage_running = 0 WHERE id = 1").execute(&ctx.db).await.unwrap();
    let c = ctx.clone();
    let waiting = tokio::spawn(async move { pipeline::run(&c, 1, 0, false, Some(1), false).await });
    tokio::time::sleep(Duration::from_millis(200)).await;

    // The only slot goes to a text that is further on.
    start(&ctx, 1, 2).await.unwrap();
    assert_eq!((calls(&phrasly).await, waiting.is_finished()), (1, false));

    db::set_run_status(&ctx.db, 1, "cancelled").await.unwrap();
    ctx.stops.send_replace(());
    waiting.await.unwrap();
    assert_eq!(draft(&ctx, 1).await, ("waiting".into(), "".into()));
    drop(busy);
}
