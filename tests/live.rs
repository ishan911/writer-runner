//! The page's live rows and batch, and its paid click, against MariaDB with a
//! stand-in for Laravel. Runs only when told where (see tests/stop.rs):
//!   WR_TEST_MYSQL_URL=mysql://root:t@127.0.0.1:33306/t cargo test --test live

use axum::body::Body;
use axum::http::{Request, StatusCode};
use futures::StreamExt;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use writer_runner::config::Config;
use writer_runner::db::Pool;
use writer_runner::web::laravel::Laravel;
use writer_runner::web::sites::{Site, Sites};
use writer_runner::web::{App, auth, router};

const SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";

async fn site(name: &str, laravel: &str) -> Option<(axum::Router, Pool)> {
    let mysql = std::env::var("WR_TEST_MYSQL_URL").ok()?;
    let root = Pool::connect(&mysql).await.expect("mysql");
    for sql in [format!("DROP DATABASE IF EXISTS {name}"), format!("CREATE DATABASE {name}")] {
        sqlx::query(sqlx::AssertSqlSafe(sql)).execute(&root).await.unwrap();
    }
    let db = Pool::connect(&format!("{}/{name}", mysql.rsplit_once('/').unwrap().0)).await.unwrap();
    for sql in [
        "CREATE TABLE games (id BIGINT UNSIGNED PRIMARY KEY, name VARCHAR(255) NOT NULL, engine_id BIGINT UNSIGNED NULL, published_at TIMESTAMP NULL, deleted_at TIMESTAMP NULL)",
        "CREATE TABLE engines (id BIGINT UNSIGNED PRIMARY KEY, name VARCHAR(50), slug VARCHAR(50), deleted_at TIMESTAMP NULL)",
        "CREATE TABLE tags (id BIGINT UNSIGNED PRIMARY KEY, name VARCHAR(50), deleted_at TIMESTAMP NULL)",
        "CREATE TABLE game_tag (game_id BIGINT UNSIGNED, tag_id BIGINT UNSIGNED)",
        "CREATE TABLE media (id BIGINT UNSIGNED PRIMARY KEY, model_type VARCHAR(255), model_id BIGINT UNSIGNED, collection_name VARCHAR(50), disk VARCHAR(50),
            file_name VARCHAR(255), generated_conversions LONGTEXT, order_column INT UNSIGNED NULL)",
        "CREATE TABLE description_drafts (
            id BIGINT UNSIGNED PRIMARY KEY, game_id BIGINT UNSIGNED NOT NULL, status VARCHAR(20) NOT NULL, stage_running TINYINT UNSIGNED NULL, step TINYINT UNSIGNED NOT NULL DEFAULT 0,
            attention_reason VARCHAR(30) NULL, error TEXT NULL, activity LONGTEXT NULL, text_step1 LONGTEXT NULL, final_text LONGTEXT NULL, edited TINYINT(1) NOT NULL DEFAULT 0, before_approval LONGTEXT NULL,
            ai_after TINYINT UNSIGNED NULL, ai_stale TINYINT(1) NOT NULL DEFAULT 0, ai_classes_after LONGTEXT NULL, rating_3 TINYINT UNSIGNED NULL,
            meta_title VARCHAR(255) NULL, meta_description TEXT NULL, meta_unique TINYINT(1) NOT NULL DEFAULT 0, meta_tags LONGTEXT NULL, tag_research LONGTEXT NULL, banned_hits LONGTEXT NULL,
            finished_at TIMESTAMP NULL, created_at TIMESTAMP NULL, updated_at TIMESTAMP NULL)",
        "CREATE TABLE writer_runs (id BIGINT UNSIGNED PRIMARY KEY, source VARCHAR(20) NOT NULL, kind VARCHAR(12) NULL, status VARCHAR(16) NOT NULL, total INT UNSIGNED NOT NULL DEFAULT 0)",
        "CREATE TABLE writer_run_items (id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY, run_id BIGINT UNSIGNED NOT NULL, draft_id BIGINT UNSIGNED NOT NULL, status VARCHAR(16) NOT NULL DEFAULT 'queued',
            stage TINYINT UNSIGNED NULL, ms_stage0 INT UNSIGNED NULL, ms_stage1 INT UNSIGNED NULL, ms_stage2 INT UNSIGNED NULL, ms_stage3 INT UNSIGNED NULL, updated_at TIMESTAMP NULL)",
        "CREATE TABLE description_writer_settings (`key` VARCHAR(255) PRIMARY KEY, `value` LONGTEXT NULL)",
        "INSERT INTO games (id, name) VALUES (1, 'One'), (2, 'Two'), (3, 'Three'), (4, 'Four')",
        // One is running, Two waits for a slot, Three was only picked in Content
        // Writer, Four has a text.
        "INSERT INTO description_drafts (id, game_id, status, stage_running, step, final_text, updated_at) VALUES
            (1, 1, 'running', 1, 1, NULL, '2026-12-01 10:00:00'), (2, 2, 'running', 0, 0, NULL, '2026-12-01 10:00:00'),
            (3, 3, 'waiting', NULL, 0, NULL, '2026-12-01 10:00:00'), (4, 4, 'ready', NULL, 3, 'Some text.', '2026-12-01 10:00:00')",
        "INSERT INTO writer_runs (id, source, status, total) VALUES (7, 'page', 'running', 2), (8, 'batch', 'running', 1)",
        "INSERT INTO writer_run_items (run_id, draft_id, status, stage) VALUES (7, 1, 'running', 1), (7, 2, 'queued', NULL), (8, 4, 'done', 3)",
    ] {
        sqlx::query(sql).execute(&db).await.unwrap();
    }
    let cfg = Arc::new(Config {
        raw: json!({"app": {"url": laravel}, "description_writer": {"defaults": {}, "runner": {"secret": SECRET, "caps": {"stages": 20, "phrasly": 5}}}}),
        path: "test".into(),
    });
    let laravel = Arc::new(Laravel::new(reqwest::Client::new(), &cfg));
    Some((router(Arc::new(App::new(Arc::new(Sites::new(Site::home(cfg, db.clone(), laravel)))).unwrap())), db))
}

fn cookie() -> String {
    let user = auth::User { uid: 7, name: "A".into(), exp: 0 };
    format!("{}={}", auth::COOKIE, auth::session(SECRET, &user, chrono::Utc::now().timestamp()))
}

#[tokio::test]
async fn the_page_hears_of_rows_as_they_change() {
    let Some((app, db)) = site("wr_live", "http://127.0.0.1:1").await else { return };
    let res = app.oneshot(Request::get("/api/live?site=127.0.0.1:1").header("cookie", cookie()).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let mut events = res.into_body().into_data_stream();
    let mut next = async || -> Value {
        let bytes = tokio::time::timeout(Duration::from_secs(12), events.next()).await.expect("an event").unwrap().unwrap();
        serde_json::from_str(std::str::from_utf8(&bytes).unwrap().trim().strip_prefix("data: ").unwrap()).unwrap()
    };

    let first = next().await;
    let mut rows: Vec<_> = first["rows"].as_array().unwrap().iter().map(|r| (r["game"].as_str().unwrap(), r["status"].as_str().unwrap(), r["at"].as_str().unwrap(), r["run"].as_i64())).collect();
    rows.sort();
    // Each row names the page batch that wrote it, so the page can show that
    // batch alone; Four was written by the Writer queue's batch, not the page's.
    assert_eq!(rows, [("Four", "ready", "2026-12-01T10:00:00Z", None), ("One", "running", "", Some(7)), ("Two", "queued", "", Some(7))]);
    let b = &first["batch"];
    // The page's own batch, not the newer one from the Writer queue.
    assert_eq!((&b["id"], &b["total"], &b["done"], &b["busy"]), (&json!(7), &json!(2), &json!(0), &json!(2)));
    assert!(b["left_ms"].as_i64().unwrap() > 60_000);

    // Only what changed: One is finished, Two is still waiting.
    for sql in [
        "UPDATE description_drafts SET status = 'attention', stage_running = NULL, error = 'The run was cancelled.', finished_at = '2026-12-01 10:01:00', updated_at = '2026-12-01 10:01:00' WHERE id = 1",
        "UPDATE writer_run_items SET status = 'cancelled', updated_at = '2026-12-01 10:01:00' WHERE draft_id = 1",
        "UPDATE games SET deleted_at = '2026-12-01 10:01:00' WHERE id = 4",
    ] {
        sqlx::query(sql).execute(&db).await.unwrap();
    }
    // The statements above can fall on both sides of a look.
    let (mut one, mut gone, mut done) = (Value::Null, vec![], 0);
    while one.is_null() || gone.is_empty() || done == 0 {
        let e = next().await;
        for r in e["rows"].as_array().unwrap() {
            assert_eq!(r["id"], 1);
            one = r.clone();
        }
        gone.extend(e["gone"].as_array().unwrap().iter().cloned());
        done = e["batch"]["done"].as_i64().unwrap();
        if one.is_null() || gone.is_empty() {
            sqlx::query("UPDATE description_drafts SET updated_at = '2026-12-01 10:02:00' WHERE id = 1").execute(&db).await.unwrap();
        }
    }
    assert_eq!((one["label"].as_str(), gone), (Some("Stopped part-way"), vec![json!(4)]));
}

#[tokio::test]
async fn generate_opens_a_batch_and_starts_all_of_it() {
    let laravel = MockServer::start().await;
    // Before the mocks: without a database this ends here, and they would
    // fail the test for never being called.
    let Some((app, _)) = site("wr_generate", &laravel.uri()).await else { return };
    Mock::given(method("POST")).and(path("/api/writer-page/runs")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"run": 9, "total": 60}))).expect(1).mount(&laravel).await;
    // Ten left after the first part, then done.
    let start = || Mock::given(method("POST")).and(path("/api/writer-page/runs/9/start"));
    start().respond_with(ResponseTemplate::new(200).set_body_json(json!({"remaining": 10}))).up_to_n_times(1).mount(&laravel).await;
    start().respond_with(ResponseTemplate::new(200).set_body_json(json!({"remaining": 0}))).mount(&laravel).await;
    let click = |ours: bool| {
        let r = Request::post("/api/runs").header("cookie", cookie()).header("x-writer-site", laravel.address().to_string()).header("content-type", "application/json");
        let r = if ours { r.header("x-writer-page", "1").header("sec-fetch-site", "same-origin") } else { r.header("sec-fetch-site", "same-site") };
        app.clone().oneshot(r.body(Body::from(r#"{"count":60,"confirmed":true}"#)).unwrap())
    };

    // Another subdomain's page, with the admin's own cookie.
    assert_eq!(click(false).await.unwrap().status(), StatusCode::FORBIDDEN);
    assert!(laravel.received_requests().await.unwrap().is_empty());

    assert_eq!(click(true).await.unwrap().status(), StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(3500)).await;
    let calls = laravel.received_requests().await.unwrap();
    let seen: Vec<_> = calls.iter().map(|c| (c.url.path().to_string(), c.headers["x-writer-user"].to_str().unwrap().to_string())).collect();
    let (open, part) = ("/api/writer-page/runs".to_string(), "/api/writer-page/runs/9/start".to_string());
    assert_eq!(seen, [(open, "7".to_string()), (part.clone(), "0".into()), (part, "0".into())]);
    assert_ne!(calls[1].body, calls[2].body, "each call signs differently");
}

#[tokio::test]
async fn review_clicks_go_to_laravel_as_the_admin() {
    let laravel = MockServer::start().await;
    // Before the mocks: without a database this ends here, and they would
    // fail the test for never being called.
    let Some((app, db)) = site("wr_review", &laravel.uri()).await else { return };
    let answer = |p: &str, v: Value| Mock::given(method("POST")).and(path(p)).respond_with(ResponseTemplate::new(200).set_body_json(v));
    answer("/api/writer-page/drafts/approve", json!({"done": [4], "refused": []})).expect(1).mount(&laravel).await;
    answer("/api/writer-page/drafts/regenerate", json!({"run": 7, "total": 3})).expect(1).mount(&laravel).await;
    // A rewrite that joined a batch still has to be started.
    answer("/api/writer-page/runs/7/start", json!({"remaining": 0})).expect(1).mount(&laravel).await;
    let call = |uri: &str, body: Option<&str>| {
        let r = Request::builder().method(if body.is_some() { "POST" } else { "GET" }).uri(uri).header("cookie", cookie()).header("x-writer-site", laravel.address().to_string()).header("content-type", "application/json");
        app.clone().oneshot(r.header("x-writer-page", "1").body(Body::from(body.unwrap_or("").to_string())).unwrap())
    };

    assert_eq!(call("/api/drafts/approve", Some(r#"{"drafts":[4],"anyway":true}"#)).await.unwrap().status(), StatusCode::OK);
    assert_eq!(call("/api/drafts/regenerate", Some(r#"{"drafts":[4]}"#)).await.unwrap().status(), StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let calls = laravel.received_requests().await.unwrap();
    let sent: Value = serde_json::from_slice(&calls[0].body).unwrap();
    assert_eq!((&sent["drafts"], &sent["anyway"], calls[0].headers["x-writer-user"].to_str().unwrap()), (&json!([4]), &json!(true), "7"));

    // A rewrite waiting for its turn shows where it starts, a sent text whether it can be undone.
    for sql in [
        "INSERT INTO writer_run_items (run_id, draft_id, status, stage) VALUES (7, 4, 'queued', 1)",
        "UPDATE description_drafts SET status = 'approved', before_approval = '{}', final_text = 'x' WHERE id = 3",
        "INSERT INTO tags (id, name) VALUES (1, 'Own')",
        "INSERT INTO game_tag VALUES (4, 1)",
        r#"UPDATE description_drafts SET tag_research = '{"state":"done","at":"2026-12-01T10:00:00+00:00","found":[3]}' WHERE id = 4"#,
        // Asked for weeks ago and never answered.
        r#"UPDATE description_drafts SET tag_research = '{"state":"running","at":"2026-12-01T10:00:00+00:00"}' WHERE id = 1"#,
        r#"UPDATE description_drafts SET meta_tags = '[{"id":1,"name":"Own","approved":true},{"id":2,"name":"Yes","approved":true},{"id":3,"name":"Maybe"}]' WHERE id = 4"#,
    ] {
        sqlx::query(sql).execute(&db).await.unwrap();
    }
    let body = axum::body::to_bytes(call("/api/rows", None).await.unwrap().into_body(), usize::MAX).await.unwrap();
    let rows: Value = serde_json::from_slice(&body).unwrap();
    let row = |id: i64| rows["rows"].as_array().unwrap().iter().find(|r| r["id"] == id).unwrap().clone();
    assert_eq!((&row(4)["status"], &row(4)["stage"], &row(4)["can_undo"]), (&json!("queued"), &json!(1), &json!(false)));
    assert_eq!(row(4)["added"], json!([{"id": 1, "name": "Own", "on_game": true}, {"id": 2, "name": "Yes", "on_game": false}]));
    assert_eq!(row(4)["suggested"], json!([{"id": 3, "name": "Maybe", "on_game": false}]));
    assert_eq!((&row(4)["deeper"], &row(4)["fresh"], &row(1)["deeper"], &row(3)["deeper"]), (&json!("done"), &json!([3]), &json!("failed"), &json!("")));
    assert_eq!((&row(3)["status"], &row(3)["can_undo"]), (&json!("sent"), &json!(true)));
}

#[tokio::test]
async fn a_regeneration_keeps_the_list_it_was_in() {
    // Danny, 2026-12-23: Regenerate with nothing being written opened a batch of
    // one, and the page listed it as "Latest batch", hiding all the others.
    let Some((app, db)) = site("wr_live_regen", "http://127.0.0.1:1").await else { return };
    for sql in [
        "UPDATE writer_runs SET kind = 'generate', status = 'done' WHERE id = 7",
        "INSERT INTO writer_runs (id, source, kind, status, total) VALUES (9, 'page', 'regenerate', 'running', 1)",
        "INSERT INTO writer_run_items (run_id, draft_id, status, stage) VALUES (9, 1, 'queued', 1), (9, 3, 'queued', 1)",
    ] {
        sqlx::query(sql).execute(&db).await.unwrap();
    }
    let res = app.oneshot(Request::get("/api/live?site=127.0.0.1:1").header("cookie", cookie()).body(Body::empty()).unwrap()).await.unwrap();
    let mut events = res.into_body().into_data_stream();
    let bytes = tokio::time::timeout(Duration::from_secs(12), events.next()).await.expect("an event").unwrap().unwrap();
    let first: Value = serde_json::from_str(std::str::from_utf8(&bytes).unwrap().trim().strip_prefix("data: ").unwrap()).unwrap();

    // The bar follows the regeneration; the list stays the Generate batch.
    assert_eq!((&first["batch"]["id"], &first["batch"]["view"]), (&json!(9), &json!(7)));
    let mut runs: Vec<_> = first["rows"].as_array().unwrap().iter().map(|r| (r["game"].as_str().unwrap().to_string(), r["run"].as_i64())).collect();
    runs.sort();
    // One stays in batch 7 though it is regenerated; Three was only regenerated.
    assert_eq!(runs, [("Four".into(), None), ("One".into(), Some(7)), ("Three".into(), None), ("Two".into(), Some(7))]);
}
