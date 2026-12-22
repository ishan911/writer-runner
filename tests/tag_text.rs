//! A tag footer text through its three steps (pipeline::tag_text), against
//! MariaDB and Redis with stand-ins for OpenAI, Phrasly and the AI check. Like
//! tests/stop.rs, it runs only when told where:
//!   WR_TEST_MYSQL_URL=mysql://root:t@127.0.0.1:33306/t WR_TEST_REDIS_URL=redis://127.0.0.1:36379 cargo test --test tag_text

use serde_json::{Value, json};
use sqlx::Row;
use std::sync::Arc;
use wiremock::matchers::{body_string_contains, method};
use wiremock::{Mock, MockServer, ResponseTemplate};
use writer_runner::config::Config;
use writer_runner::db::Pool;
use writer_runner::pipeline::{Caps, Ctx, tag_text};
use writer_runner::providers::{detector::Detector, openai::OpenAi, phrasly::Phrasly};
use writer_runner::redis::Redis;
use writer_runner::web::laravel::Laravel;

/// Each call's last system line names it, as TagTextGenerator's formats do.
const DRAFT: &str = "DRAFT-FORMAT-LINE";
const FINAL: &str = "FINAL-FORMAT-LINE";
const RATING: &str = "RATING-FORMAT-LINE";

struct Site {
    ctx: Arc<Ctx>,
    openai: MockServer,
    phrasly: MockServer,
    detector: MockServer,
}

async fn site(name: &str) -> Option<Site> {
    let mysql = std::env::var("WR_TEST_MYSQL_URL").ok()?;
    let redis = std::env::var("WR_TEST_REDIS_URL").ok()?;
    let root = Pool::connect(&mysql).await.expect("mysql");
    for sql in [format!("DROP DATABASE IF EXISTS {name}"), format!("CREATE DATABASE {name}")] {
        sqlx::query(sqlx::AssertSqlSafe(sql)).execute(&root).await.unwrap();
    }
    let db = Pool::connect(&format!("{}/{name}", mysql.rsplit_once('/').unwrap().0)).await.unwrap();
    // The site's columns and types (bsfg's tag_texts migrations).
    for sql in [
        "CREATE TABLE tags (id BIGINT UNSIGNED PRIMARY KEY, name VARCHAR(50), translation_meaning TEXT NULL, text LONGTEXT NULL)",
        "CREATE TABLE tag_texts (id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY, name VARCHAR(191) NOT NULL, name_key VARCHAR(191) NOT NULL UNIQUE,
            tag_id BIGINT UNSIGNED NULL, status VARCHAR(16) NOT NULL DEFAULT 'imported', run_token VARCHAR(36) NULL, error TEXT NULL,
            text_draft TEXT NULL, text_humanized TEXT NULL, text_final TEXT NULL, meta_title VARCHAR(191) NULL, meta_description VARCHAR(400) NULL,
            ai_human TINYINT UNSIGNED NULL, ai_human_humanized TINYINT UNSIGNED NULL, quality_draft TINYINT UNSIGNED NULL, quality_final TINYINT UNSIGNED NULL,
            phrasly_runs TINYINT UNSIGNED NOT NULL DEFAULT 0, phrasly_mode VARCHAR(16) NULL, words SMALLINT UNSIGNED NULL,
            written_at TIMESTAMP NULL, edited_at TIMESTAMP NULL, created_at TIMESTAMP NULL, updated_at TIMESTAMP NULL)",
        "CREATE TABLE description_writer_settings (`key` VARCHAR(255) PRIMARY KEY, `value` LONGTEXT NULL)",
        "INSERT INTO tags (id, name, translation_meaning, text) VALUES (5, 'Maid', 'Games with maids.', 'The site''s own footer.')",
    ] {
        sqlx::query(sql).execute(&db).await.unwrap();
    }
    let (openai, phrasly, detector) = (MockServer::start().await, MockServer::start().await, MockServer::start().await);
    let cfg = Arc::new(Config {
        raw: json!({
            "redis": {"url": redis, "prefix": format!("{name}:")},
            "description_writer": {
                "defaults": {"phrasly_mode": "strong", "target_ai": 20, "model": "m"},
                "openai": {"base_url": openai.uri(), "key": "k"},
                "humanizer": {"driver": "phrasly", "phrasly": {"url": phrasly.uri(), "key": "k"}},
                "tag_text": {"title_max": 55, "description_max": 160, "title": "{tag} Porn Games: Play Free Online", "title_short": "{tag} Porn Games",
                    "description": "Play free {tag} porn games.", "description_short": "Play {tag}."},
                "runner": {"caps": {"stages": 4}},
            },
            "ai_detection": {"driver": "phrasly", "drivers": {"phrasly": {"url": detector.uri(), "key": "k"}}},
            "fragments": {
                "ContentGenerator": {"FENCE_RULE": "FENCE", "SCRUB_RULE": "SCRUB", "RATING_FORMAT": RATING},
                "TagTextGenerator": {"DRAFT_FORMAT": DRAFT, "FINAL_FORMAT": FINAL},
            },
            "prompts": {
                "catalogue": {
                    "tag_text": {"setting": "tag_text_prompt", "file": "tag-text"},
                    "tag_text_final": {"setting": "tag_text_final_prompt", "file": "tag-text-final"},
                    "tag_text_rating": {"setting": "tag_text_rating_prompt", "file": "tag-text-rating"},
                },
                "files": {"tag-text": "Write a tag text.", "tag-text-final": "Fix it.", "tag-text-rating": "Score it."},
            },
        }),
        path: "test".into(),
    });
    let http = reqwest::Client::new();
    let mut ph = Phrasly::new(http.clone(), &cfg);
    ph.retry_base = std::time::Duration::from_millis(10);
    let mut det = Detector::new(http.clone(), &cfg);
    det.retry_base = std::time::Duration::from_millis(10);
    let ctx = Ctx {
        db,
        redis: Redis::connect(&cfg).await.expect("redis"),
        openai: OpenAi::new(http.clone(), &cfg),
        phrasly: ph,
        detector: det,
        laravel: Arc::new(Laravel::new(http, &cfg)),
        stops: tokio::sync::watch::Sender::new(()),
        caps: Caps::from_config(&cfg),
        cfg,
    };
    Some(Site { ctx: Arc::new(ctx), openai, phrasly, detector })
}

fn chat(text: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"choices": [{"message": {"content": text}, "finish_reason": "stop"}], "usage": {"prompt_tokens": 1, "completion_tokens": 1}}))
}

impl Site {
    /// The AI writes, fixes and scores; Phrasly rewrites; the check says `ai` % AI.
    async fn answers(&self, ai: i64) {
        let o = &self.openai;
        Mock::given(method("POST")).and(body_string_contains(DRAFT)).respond_with(chat("The **draft** about maids.")).mount(o).await;
        Mock::given(method("POST")).and(body_string_contains(FINAL)).respond_with(chat("<humanized>The final text about maids, fixed.</humanized>")).mount(o).await;
        Mock::given(method("POST")).and(body_string_contains(RATING)).respond_with(chat(r#"{"rating": 8.4}"#)).mount(o).await;
        Mock::given(method("POST")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"text": "The draft about maids, humanized."}))).mount(&self.phrasly).await;
        Mock::given(method("POST")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {"AI": ai}}))).mount(&self.detector).await;
    }

    /// A row as Laravel's claim leaves it: Queued, with a token.
    async fn claimed(&self, token: &str, extra: &str) -> i64 {
        let sql = format!("INSERT INTO tag_texts (name, name_key, tag_id, status, run_token{}) VALUES ('Maid', 'maid', 5, 'queued', ?{})", extra.split_once('|').map_or("", |(c, _)| c), extra.split_once('|').map_or("", |(_, v)| v));
        sqlx::query(sqlx::AssertSqlSafe(sql)).bind(token).execute(&self.ctx.db).await.unwrap().last_insert_id() as i64
    }

    async fn row(&self, id: i64) -> Value {
        let r = sqlx::query("SELECT *, CAST(written_at IS NOT NULL AS SIGNED) written FROM tag_texts WHERE id = ?").bind(id).fetch_one(&self.ctx.db).await.unwrap();
        let s = |c: &str| r.try_get::<Option<String>, _>(c).ok().flatten().map_or(Value::Null, Value::from);
        let n = |c: &str| r.try_get::<Option<i64>, _>(c).ok().flatten().or_else(|| r.try_get::<Option<u8>, _>(c).ok().flatten().map(i64::from)).or_else(|| r.try_get::<Option<u16>, _>(c).ok().flatten().map(i64::from)).map_or(Value::Null, Value::from);
        json!({
            "status": s("status"), "token": s("run_token"), "error": s("error"), "draft": s("text_draft"), "humanized": s("text_humanized"), "final": s("text_final"),
            "title": s("meta_title"), "description": s("meta_description"), "ai_human": n("ai_human"), "ai_human_humanized": n("ai_human_humanized"),
            "quality_draft": n("quality_draft"), "quality_final": n("quality_final"), "runs": n("phrasly_runs"), "mode": s("phrasly_mode"), "words": n("words"),
            "written": r.get::<i64, _>("written"),
        })
    }

    async fn calls(m: &MockServer) -> usize {
        m.received_requests().await.unwrap().len()
    }
}

#[tokio::test]
async fn writes_all_three_steps_and_never_the_tag() {
    let Some(s) = site("wr_tag_full").await else { return };
    s.answers(9).await;
    let id = s.claimed("t1", "").await;
    tag_text::run(&s.ctx, id, "t1", "draft", false).await;

    let r = s.row(id).await;
    assert_eq!(r["status"], "ready", "{r}");
    assert_eq!((&r["token"], &r["error"]), (&Value::Null, &Value::Null));
    // Markdown stripped and the fence tags taken off the final step's answer, as PHP.
    assert_eq!((r["draft"].as_str(), r["humanized"].as_str(), r["final"].as_str()), (Some("The **draft** about maids."), Some("The draft about maids, humanized."), Some("The final text about maids, fixed.")));
    assert_eq!((&r["quality_draft"], &r["quality_final"], &r["ai_human"], &r["ai_human_humanized"]), (&json!(8), &json!(8), &json!(91), &json!(91)));
    assert_eq!((&r["runs"], &r["mode"], &r["words"], &r["written"]), (&json!(1), &json!("strong"), &json!(6), &json!(1)));
    assert_eq!((r["title"].as_str(), r["description"].as_str()), (Some("Maid Porn Games: Play Free Online"), Some("Play free Maid porn games.")));
    // 2 writes + 2 scores; the meaning went with each.
    let asks = s.openai.received_requests().await.unwrap();
    assert_eq!(asks.len(), 4);
    assert!(asks.iter().all(|q| String::from_utf8_lossy(&q.body).contains("Games with maids.")));
    let fin = asks.iter().map(|q| String::from_utf8_lossy(&q.body).to_string()).find(|b| b.contains(FINAL)).unwrap();
    assert!(fin.contains("Write a tag text.") && fin.contains("Fix it.") && fin.contains("SCRUB") && fin.contains("TEXT TO SCRUB"), "{fin}");
    // Nothing here touches the site's tag.
    let t: (Option<String>,) = sqlx::query_as("SELECT text FROM tags WHERE id = 5").fetch_one(&s.ctx.db).await.unwrap();
    assert_eq!(t.0.as_deref(), Some("The site's own footer."));
}

#[tokio::test]
async fn reads_as_ai_over_the_pass_mark() {
    let Some(s) = site("wr_tag_ai").await else { return };
    s.answers(62).await;
    let id = s.claimed("t1", "").await;
    tag_text::run(&s.ctx, id, "t1", "draft", false).await;
    let r = s.row(id).await;
    assert_eq!((&r["status"], &r["ai_human"]), (&json!("ai"), &json!(38)));
}

#[tokio::test]
async fn a_row_claimed_again_is_left_alone_and_nothing_is_paid() {
    let Some(s) = site("wr_tag_stale").await else { return };
    s.answers(9).await;
    let id = s.claimed("newer", "").await;
    tag_text::run(&s.ctx, id, "older", "draft", false).await;
    assert_eq!(Site::calls(&s.openai).await, 0);
    let r = s.row(id).await;
    assert_eq!((&r["status"], &r["token"]), (&json!("queued"), &json!("newer")));
}

#[tokio::test]
async fn a_failed_step_is_named_and_the_steps_before_it_kept() {
    let Some(s) = site("wr_tag_fail").await else { return };
    Mock::given(method("POST")).and(body_string_contains(DRAFT)).respond_with(chat("The draft.")).mount(&s.openai).await;
    Mock::given(method("POST")).and(body_string_contains(RATING)).respond_with(chat(r#"{"rating": 6}"#)).mount(&s.openai).await;
    // 400: not retried, so one paid try.
    Mock::given(method("POST")).respond_with(ResponseTemplate::new(400).set_body_string("bad text")).mount(&s.phrasly).await;
    let id = s.claimed("t1", "").await;
    tag_text::run(&s.ctx, id, "t1", "draft", false).await;
    let r = s.row(id).await;
    assert_eq!((&r["status"], &r["token"], &r["draft"], &r["humanized"]), (&json!("failed"), &Value::Null, &json!("The draft."), &Value::Null));
    assert!(r["error"].as_str().unwrap().starts_with("Step 2 (Phrasly) failed. Phrasly error 400"), "{}", r["error"]);
    assert_eq!(Site::calls(&s.detector).await, 0);
}

#[tokio::test]
async fn the_final_step_alone_reuses_the_saved_texts() {
    let Some(s) = site("wr_tag_final").await else { return };
    s.answers(9).await;
    let id = s.claimed("t1", ", text_draft, text_humanized, phrasly_runs|, 'Old draft.', 'Old humanized.', 2").await;
    tag_text::run(&s.ctx, id, "t1", "final", false).await;
    let r = s.row(id).await;
    assert_eq!((&r["status"], &r["draft"], &r["humanized"], &r["runs"]), (&json!("ready"), &json!("Old draft."), &json!("Old humanized."), &json!(2)));
    assert_eq!(Site::calls(&s.phrasly).await, 0);
    // The fix and its score: no new draft.
    assert_eq!(Site::calls(&s.openai).await, 2);
    let fin = String::from_utf8_lossy(&s.openai.received_requests().await.unwrap()[0].body).to_string();
    assert!(fin.contains("Old draft.") && fin.contains("Old humanized."));
}

#[tokio::test]
async fn a_restart_goes_on_from_where_the_run_got_to() {
    let Some(s) = site("wr_tag_resume").await else { return };
    let id = s.claimed("t1", "").await;
    assert_eq!(tag_text::resume_from(&s.ctx.db, id, "draft").await.unwrap(), "draft");
    sqlx::query("UPDATE tag_texts SET status = 'finalizing' WHERE id = ?").bind(id).execute(&s.ctx.db).await.unwrap();
    assert_eq!(tag_text::resume_from(&s.ctx.db, id, "draft").await.unwrap(), "final");
    assert!(tag_text::still_claimed(&s.ctx.db, id, "t1").await.unwrap());
    assert!(!tag_text::still_claimed(&s.ctx.db, id, "other").await.unwrap());
}
