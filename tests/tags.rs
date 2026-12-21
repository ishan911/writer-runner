//! "Research deeper": one search per ask, told to Laravel, nothing written to
//! the draft here. Against MariaDB and Redis with stand-ins for OpenAI and
//! Laravel; runs only when told where (see tests/stop.rs).

use serde_json::{Value, json};
use std::sync::Arc;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use writer_runner::config::Config;
use writer_runner::db::Pool;
use writer_runner::pipeline::{Caps, Ctx, tags};
use writer_runner::providers::{detector::Detector, openai::OpenAi, phrasly::Phrasly};
use writer_runner::redis::Redis;
use writer_runner::web::laravel::Laravel;

async fn setup(name: &str, api: &str, laravel: &str) -> Option<Ctx> {
    let mysql = std::env::var("WR_TEST_MYSQL_URL").ok()?;
    let redis = std::env::var("WR_TEST_REDIS_URL").ok()?;
    let root = Pool::connect(&mysql).await.expect("mysql");
    for sql in [format!("DROP DATABASE IF EXISTS {name}"), format!("CREATE DATABASE {name}")] {
        sqlx::query(sqlx::AssertSqlSafe(sql)).execute(&root).await.unwrap();
    }
    let db = Pool::connect(&format!("{}/{name}", mysql.rsplit_once('/').unwrap().0)).await.unwrap();
    for sql in [
        "CREATE TABLE games (id BIGINT UNSIGNED PRIMARY KEY, name VARCHAR(255) NOT NULL, developer_name VARCHAR(255) NULL, developer_links LONGTEXT NULL, text LONGTEXT NULL, engine_id BIGINT UNSIGNED NULL)",
        "CREATE TABLE engines (id BIGINT UNSIGNED PRIMARY KEY, name VARCHAR(50), slug VARCHAR(50), deleted_at TIMESTAMP NULL)",
        "CREATE TABLE tags (id BIGINT UNSIGNED PRIMARY KEY, name VARCHAR(50), deleted_at TIMESTAMP NULL)",
        "CREATE TABLE game_tag (game_id BIGINT UNSIGNED, tag_id BIGINT UNSIGNED)",
        "CREATE TABLE f95_scraped_games (id BIGINT UNSIGNED PRIMARY KEY, game_id BIGINT UNSIGNED, thread_url TEXT, version VARCHAR(50), tags LONGTEXT, prefixes LONGTEXT, developer LONGTEXT, payload LONGTEXT)",
        "CREATE TABLE description_writer_settings (`key` VARCHAR(255) PRIMARY KEY, `value` LONGTEXT NULL)",
        "CREATE TABLE description_drafts (id BIGINT UNSIGNED PRIMARY KEY, game_id BIGINT UNSIGNED NOT NULL, status VARCHAR(20) NOT NULL, final_text LONGTEXT NULL, text_step1 LONGTEXT NULL,
            research LONGTEXT NULL, meta_tags LONGTEXT NULL, tag_research LONGTEXT NULL)",
        "INSERT INTO games (id, name) VALUES (1, 'The Maid')",
        "INSERT INTO tags (id, name) VALUES (1, 'Own'), (2, 'Removed'), (3, 'Maid'), (4, 'Office')",
        "INSERT INTO game_tag VALUES (1, 1)",
        r#"INSERT INTO description_drafts VALUES (5, 1, 'ready', 'She cleans the mansion.', NULL, '{"facts":["A maid works in a mansion."],"sources":["https://example.com/a"]}',
            '[{"id":2,"name":"Removed","removed":true}]', '{"state":"running","at":"2026-12-01T10:00:00+00:00"}')"#,
    ] {
        sqlx::query(sql).execute(&db).await.unwrap();
    }
    let cfg = Arc::new(Config {
        raw: json!({
            "app": {"url": laravel},
            "redis": {"url": redis, "prefix": format!("{name}:")},
            "description_writer": {"defaults": {"research_model": "m"}, "openai": {"key": "k", "url": api, "base_url": api}, "runner": {"secret": "s", "caps": {}}},
            "prompts": {"catalogue": {"deep_tags": {"setting": "deep_tags_prompt", "file": "deep-tags"}}, "files": {"deep-tags": "FIND MISSING TAGS"}},
        }),
        path: "test".into(),
    });
    let http = reqwest::Client::new();
    Some(Ctx {
        db,
        redis: Redis::connect(&cfg).await.expect("redis"),
        openai: OpenAi::new(http.clone(), &cfg),
        phrasly: Phrasly::new(http.clone(), &cfg),
        detector: Detector::new(http.clone(), &cfg),
        laravel: Arc::new(Laravel::new(http, &cfg)),
        stops: tokio::sync::watch::Sender::new(()),
        caps: Caps::from_config(&cfg),
        cfg,
    })
}

#[tokio::test]
async fn one_search_per_ask_and_its_answer_is_not_lost() {
    let (api, laravel) = (MockServer::start().await, MockServer::start().await);
    let answer = r#"{"tags_confirmed": ["Maid"], "tags_to_check": ["Office", 4]}"#;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "output": [{"content": [{"type": "output_text", "text": answer}]}],
            "usage": {"input_tokens": 900, "output_tokens": 40},
        })))
        .mount(&api)
        .await;
    let told = || Mock::given(method("POST")).and(path("/api/writer-page/drafts/5/found-tags"));
    // The site is away for a moment: told again, not searched again.
    told().respond_with(ResponseTemplate::new(503)).up_to_n_times(1).mount(&laravel).await;
    told().respond_with(ResponseTemplate::new(200).set_body_json(json!({"suggested": ["Maid", "Office"]}))).mount(&laravel).await;
    let Some(ctx) = setup("wr_tags", &api.uri(), &laravel.uri()).await else { return };

    tags::run(&ctx, 5).await;

    let sent = api.received_requests().await.unwrap();
    assert_eq!(sent.len(), 1);
    let body: Value = serde_json::from_slice(&sent[0].body).unwrap();
    let (system, user) = (body["instructions"].as_str().unwrap(), body["input"].as_str().unwrap());
    assert!(system.starts_with("FIND MISSING TAGS"));
    for part in ["She cleans the mansion.", "A maid works in a mansion.", "https://example.com/a", "flag any that look wrong): Own, Removed\n", "Own, Removed, Maid, Office"] {
        assert!(user.contains(part), "{part} is missing from:\n{user}");
    }
    let tells = laravel.received_requests().await.unwrap();
    assert_eq!(tells.len(), 2);
    let last: Value = serde_json::from_slice(&tells[1].body).unwrap();
    assert_eq!((&last["confirmed"], &last["to_check"], &last["tokens"]["prompt"]), (&json!(["Maid"]), &json!(["Office"]), &json!(900)));

    // The first call of a runner whose config.json is older than the prompt.
    let old = Config { raw: { let mut r = ctx.cfg.raw.clone(); r["prompts"] = json!({}); r }, path: "test".into() };
    let ctx = Ctx { cfg: Arc::new(old), ..ctx };
    tags::run(&ctx, 5).await;
    let told: Value = serde_json::from_slice(&laravel.received_requests().await.unwrap()[2].body).unwrap();
    assert!(told["error"].as_str().unwrap().contains("export-config"));

    // Reported, or rewritten meanwhile: the same command again pays for nothing.
    for change in [r#"tag_research = '{"state":"done"}'"#, "tag_research = NULL", r#"tag_research = '{"state":"running"}', status = 'running'"#] {
        sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE description_drafts SET {change}"))).execute(&ctx.db).await.unwrap();
        tags::run(&ctx, 5).await;
    }
    assert_eq!((api.received_requests().await.unwrap().len(), laravel.received_requests().await.unwrap().len()), (1, 3));
}
