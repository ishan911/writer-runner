//! One page and one program for several sites: nothing of one may reach another.
//! The last two tests need a database and Redis, as tests/stop.rs says.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use writer_runner::config::Config;
use writer_runner::db::Pool;
use writer_runner::pipeline::{Caps, Ctx, meta_again};
use writer_runner::providers::{detector::Detector, openai::OpenAi, phrasly::Phrasly};
use writer_runner::redis::Redis;
use writer_runner::web::laravel::{Laravel, sign_for_site};
use writer_runner::web::sites::{Site, Sites};
use writer_runner::web::{App, auth, router, rows};

const HOME: &str = "hhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhh";
const OTHER: &str = "oooooooooooooooooooooooooooooooooooooooo";

fn home(url: &str) -> Config {
    Config {
        raw: json!({
            "version": 1, "app": {"url": url}, "database": {"host": "h", "database": "home", "username": "home", "password": "home-password"},
            "redis": {"host": "h", "database": 0, "prefix": "home_"}, "media": {"disk": "bunny", "url": "https://home-cdn.example.com/media"},
            "description_writer": {
                "defaults": {"model": "gpt"}, "openai": {"key": "sk", "base_url": "https://ai.example.com"}, "humanizer": {"driver": "phrasly", "phrasly": {"key": "ph"}},
                "runner": {"secret": HOME, "listen": "127.0.0.1:9", "api_basic_auth": "a:b", "sites": ["/x"], "keys": {"commands": "writer:cmd", "processing": "writer:processing", "heartbeat": "writer:heartbeat"}, "caps": {"stages": 20, "openai": 3}},
            },
            "fragments": {"ContentGenerator": {"FENCE_RULE": "FENCE"}},
            "prompts": {
                "catalogue": {"main": {"setting": "main_prompt", "file": "main"}, "meta_title": {"setting": "meta_title_prompt", "file": "meta-title"}},
                "files": {"main": "Home's main prompt", "meta-title": "Home's title prompt", "meta-from-text": "Write a meta description."},
            },
        }),
        path: "home".into(),
    }
}

/// What jerkdolls' writer:export-config writes.
fn other(url: &str) -> Value {
    json!({
        "version": 1, "app": {"url": url}, "database": {"host": "h", "database": "other", "username": "other", "password": "p", "time_zone": "+00:00"},
        "redis": {"host": "h", "database": 5, "prefix": ""}, "media": {"disks": {"s3": "https://old.example.com", "bunny": "https://new.example.com/dev/media"}},
        "description_writer": {"runner": {"secret": OTHER, "caps": {"stages": 10}}},
        "page": {"features": ["publish"], "links": {"admin": "https://dolls.example.com/admin", "game": "https://dolls.example.com/admin/games/{id}"}},
    })
}

fn without(mut v: Value, at: &str) -> Value {
    let (parent, key) = at.rsplit_once('/').unwrap();
    v.pointer_mut(parent).unwrap().as_object_mut().unwrap().remove(key);
    v
}

#[test]
fn a_connected_site_gets_the_keys_and_nothing_that_is_the_home_sites_own() {
    let home = home("https://home.example.com");
    let cfg = Config::beside(other("https://www.Dolls.example.com/"), Path::new("other"), &home).unwrap();
    assert_eq!((cfg.str("description_writer.openai.key"), cfg.str("description_writer.runner.secret")), (Some("sk"), Some(OTHER)));
    assert_eq!((cfg.host().as_str(), cfg.str("description_writer.runner.listen"), cfg.str("description_writer.runner.api_basic_auth")), ("dolls.example.com", None, None));
    assert!(cfg.sites().is_empty() && cfg.media_base("bunny").contains("new.example.com") && cfg.str("media.url").is_none());
    assert_eq!(cfg.runner_key("commands"), "writer:cmd", "the home site's prefix is not on it");
    // Never written in the home site's words.
    assert!(!cfg.get("prompts").to_string().contains("Home's"), "{}", cfg.get("prompts"));

    // Left out is an error, never filled in from the home site.
    for gone in ["/app/url", "/database/database", "/database/host", "/database/username", "/redis/host", "/redis/database", "/description_writer/runner/secret"] {
        let e = Config::beside(without(other("https://dolls.example.com"), gone), Path::new("other"), &home);
        assert!(e.is_err(), "{gone} was filled in");
    }
    // The program would follow this and not the number.
    let mut url = other("https://dolls.example.com");
    url["redis"]["url"] = "redis://h:6379".into();
    assert!(Config::beside(url, Path::new("other"), &home).is_err());
}

#[test]
fn two_sites_share_the_places_at_a_provider_with_one_key() {
    let home = home("https://home.example.com");
    let caps = Caps::from_config(&home);
    let shared = Caps::beside(&Config::beside(other("https://a.example.com"), Path::new("a"), &home).unwrap(), &caps, &home);
    let _two = (caps.openai.try_acquire().unwrap(), shared.openai.try_acquire().unwrap());
    let _third = caps.openai.try_acquire().unwrap();
    assert!(shared.openai.try_acquire().is_err(), "three in all, not three each");
    assert_eq!((caps.stages.available_permits(), shared.stages.available_permits()), (20, 10));

    let mut own = other("https://b.example.com");
    own["description_writer"]["openai"] = json!({"key": "sk-own"});
    let own = Caps::beside(&Config::beside(own, Path::new("b"), &home).unwrap(), &caps, &home);
    assert!(own.openai.try_acquire().is_ok(), "another key has its own limit");
}

/// No database behind it: these tests make no query.
fn no_db() -> Pool {
    sqlx::mysql::MySqlPoolOptions::new().connect_lazy("mysql://x@127.0.0.1:1/x").unwrap()
}

/// The page with a home site and another connected to it.
async fn two() -> (axum::Router, MockServer, MockServer) {
    let (a, b) = (MockServer::start().await, MockServer::start().await);
    let home_cfg = Arc::new(home(&a.uri()));
    let cfg = Arc::new(Config::beside(other(&b.uri()), Path::new("other"), &home_cfg).unwrap());
    let http = reqwest::Client::new();
    let home_laravel = Arc::new(Laravel::new(http.clone(), &home_cfg));
    let laravel = Arc::new(Laravel::connected(http, &cfg, home_laravel.clone()));
    let sites = Sites::new(Site::home(home_cfg, no_db(), home_laravel));
    sites.connect(Arc::new(Site { name: cfg.host(), cfg, db: no_db(), laravel, ctx: None })).unwrap();
    (router(Arc::new(App::new(Arc::new(sites)).unwrap())), a, b)
}

async fn ask(app: &axum::Router, site: Option<&str>, uri: &str, body: Option<Value>) -> (StatusCode, String, String) {
    let user = auth::User { uid: 7, name: "Zoë".into(), exp: 0 };
    let cookie = format!("{}={}", auth::COOKIE, auth::session(HOME, &user, chrono::Utc::now().timestamp()));
    let mut r = Request::builder().method(if body.is_some() { "POST" } else { "GET" }).uri(uri).header(header::COOKIE, cookie).header("x-writer-page", "1").header(header::CONTENT_TYPE, "application/json");
    if let Some(s) = site {
        r = r.header("x-writer-site", s);
    }
    let res = app.clone().oneshot(r.body(Body::from(body.map(|b| b.to_string()).unwrap_or_default())).unwrap()).await.unwrap();
    let (status, csp) = (res.status(), res.headers()[header::CONTENT_SECURITY_POLICY].to_str().unwrap().to_string());
    (status, String::from_utf8(axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap().to_vec()).unwrap(), csp)
}

async fn answers(server: &MockServer, verb: &str, at: &str, with: Value) {
    Mock::given(method(verb)).and(path(at)).respond_with(ResponseTemplate::new(200).set_body_json(with)).mount(server).await;
}

#[tokio::test]
async fn a_prompt_saved_for_one_site_never_reaches_the_other() {
    let (app, a, b) = two().await;
    let name = b.address().to_string();
    answers(&a, "GET", "/api/writer-page/me", json!({"admin": true, "sites": []})).await;
    answers(&b, "POST", "/api/writer-page/prompts", json!({"version": 2})).await;
    let (status, ..) = ask(&app, Some(&name), "/api/prompts", Some(json!({"key": "main", "text": "Theirs", "version": 1}))).await;
    assert_eq!(status, StatusCode::OK);

    let home: Vec<_> = a.received_requests().await.unwrap().iter().map(|r| r.url.path().to_string()).collect();
    assert_eq!(home, ["/api/writer-page/me"], "the home site was asked who this is, and nothing else");
    let sent = &b.received_requests().await.unwrap()[0];
    let h = |k: &str| sent.headers[k].to_str().unwrap().to_string();
    assert_eq!(h("x-writer-name"), "Wm_Dqw", "Zoë");
    assert!(!sent.headers.contains_key("x-writer-user"), "our account numbers mean nothing there");
    let want = sign_for_site(OTHER, "Wm_Dqw", h("x-writer-time").parse().unwrap(), "POST", "/api/writer-page/prompts", std::str::from_utf8(&sent.body).unwrap());
    assert_eq!(h("x-writer-signature"), want);
}

#[tokio::test]
async fn someone_who_is_no_admin_any_more_changes_nothing_on_a_connected_site() {
    let (app, a, b) = two().await;
    Mock::given(method("GET")).respond_with(ResponseTemplate::new(403)).mount(&a).await;
    let name = b.address().to_string();
    for (uri, body) in [("/api/runs", json!({"count": 5})), ("/api/drafts/approve", json!({"drafts": [1]})), ("/api/drafts/1/meta", json!({})), ("/api/drafts/1/links", json!({}))] {
        let (status, text, _) = ask(&app, Some(&name), uri, Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{uri}");
        assert!(text.contains("Only an admin"), "{text}");
    }
    assert!(b.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_request_that_names_no_known_site_is_refused() {
    let (app, a, b) = two().await;
    for (site, status) in [(None, StatusCode::BAD_REQUEST), (Some(""), StatusCode::NOT_FOUND), (Some("nowhere.example.com"), StatusCode::NOT_FOUND)] {
        for (uri, body) in [("/api/start", None), ("/api/live", None), ("/api/prompts", Some(json!({"key": "main", "text": "x", "version": 1})))] {
            assert_eq!(ask(&app, site, uri, body).await.0, status, "{uri} for {site:?}");
        }
    }
    // An address with a site in it is for the event stream only.
    assert_eq!(ask(&app, None, &format!("/api/start?site={}", b.address()), None).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(ask(&app, None, "/?site=nowhere.example.com", None).await.0, StatusCode::NOT_FOUND);
    assert!(a.received_requests().await.unwrap().is_empty() && b.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn the_page_is_the_chosen_sites() {
    let (app, a, b) = two().await;
    let name = b.address().to_string();
    let (status, page, csp) = ask(&app, None, &format!("/?site={name}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains(&format!("data-site=\"{name}\" data-url=\"{}\"", b.uri())) && page.contains("no-tags no-vote") && page.contains("https://dolls.example.com/admin/games/{id}"), "{page}");
    assert!(page.contains("data-publish=\"1\"") && page.contains(">Published <b>") && !page.contains("to-approval") && !page.contains("Sent to game approval"));
    assert!(!page.contains("filament-admin/game-approval") && !page.contains("Writer settings</a>") && !page.contains("{{"));
    for from in ["https://home-cdn.example.com", "https://old.example.com", "https://new.example.com"] {
        assert!(csp.contains(from), "{csp}");
    }
    let (_, page, _) = ask(&app, None, "/", None).await;
    assert!(page.contains(&format!("data-site=\"{}\"", a.address())) && page.contains("/filament-admin/game-approval") && page.contains("<body class=\"\""));

    assert!(page.contains("data-publish=\"\"") && page.contains(">Sent to game approval <b>"));

    // The list is the home site's, with what is connected here marked.
    let listed = json!([{"site": a.address().to_string(), "connected": true}, {"site": "later.example.com", "connected": false}]);
    answers(&a, "GET", "/api/writer-page/me", json!({"admin": true, "sites": listed})).await;
    answers(&b, "GET", "/api/writer-page/start", json!({"waiting": 3})).await;
    let start: Value = serde_json::from_str(&ask(&app, Some(&name), "/api/start", None).await.1).unwrap();
    assert_eq!(start["waiting"], 3);
    assert_eq!(start["sites"], json!([{"site": a.address().to_string(), "connected": true}, {"site": name, "connected": true}, {"site": "later.example.com", "connected": false}]));
    // It does not say it has Tag footer text.
    assert_eq!(ask(&app, Some(&name), "/api/tags/rows", Some(json!({}))).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_connected_site_with_tag_texts_gets_the_tab_and_its_own_calls() {
    let (a, b) = (MockServer::start().await, MockServer::start().await);
    let home_cfg = Arc::new(home(&a.uri()));
    let mut own = other(&b.uri());
    own["page"]["features"] = json!(["publish", "tags"]);
    let cfg = Arc::new(Config::beside(own, Path::new("other"), &home_cfg).unwrap());
    let http = reqwest::Client::new();
    let home_laravel = Arc::new(Laravel::new(http.clone(), &home_cfg));
    let laravel = Arc::new(Laravel::connected(http, &cfg, home_laravel.clone()));
    let sites = Sites::new(Site::home(home_cfg, no_db(), home_laravel));
    sites.connect(Arc::new(Site { name: cfg.host(), cfg, db: no_db(), laravel, ctx: None })).unwrap();
    let app = router(Arc::new(App::new(Arc::new(sites)).unwrap()));
    let name = b.address().to_string();

    let (_, page, _) = ask(&app, None, &format!("/?site={name}"), None).await;
    assert!(page.contains("<body class=\"no-vote\""), "the tab is hidden");

    answers(&a, "GET", "/api/writer-page/me", json!({"admin": true, "sites": []})).await;
    answers(&b, "POST", "/api/writer-page/tags/rows", json!({"rows": []})).await;
    answers(&b, "POST", "/api/writer-page/tags/3/regenerate", json!({"row": {"id": 3}})).await;
    for (uri, body) in [("/api/tags/rows", json!({})), ("/api/tags/3/regenerate", json!({"from": "draft"}))] {
        assert_eq!(ask(&app, Some(&name), uri, Some(body)).await.0, StatusCode::OK, "{uri}");
    }
    assert!(a.received_requests().await.unwrap().iter().all(|r| !r.url.path().contains("/tags/")), "the home site was asked for another's tags");
}

#[tokio::test]
async fn two_sites_on_one_queue_are_never_both_served() {
    let home_cfg = Arc::new(home("https://home.example.com"));
    let http = reqwest::Client::new();
    let laravel = Arc::new(Laravel::new(http, &home_cfg));
    let sites = Sites::new(Site::home(home_cfg.clone(), no_db(), laravel.clone()));
    let site = |url: &str, number: i64| {
        let mut own = other(url);
        own["redis"]["database"] = number.into();
        let cfg = Arc::new(Config::beside(own, Path::new("x"), &home_cfg).unwrap());
        Arc::new(Site { name: cfg.host(), cfg, db: no_db(), laravel: laravel.clone(), ctx: None })
    };
    sites.connect(site("https://a.example.com", 5)).unwrap();
    assert!(sites.connect(site("https://b.example.com", 5)).unwrap_err().contains("same Redis database as a.example.com"));
    assert!(sites.connect(site("https://a.example.com", 6)).unwrap_err().contains("connected already"));
    sites.disconnect("a.example.com");
    sites.connect(site("https://b.example.com", 5)).unwrap();
}

struct Servers {
    mysql: String,
    redis: String,
}

fn servers() -> Option<Servers> {
    Some(Servers { mysql: std::env::var("WR_TEST_MYSQL_URL").ok()?, redis: std::env::var("WR_TEST_REDIS_URL").ok()? })
}

async fn database(s: &Servers, name: &str, tables: &[&str]) -> Pool {
    let root = Pool::connect(&s.mysql).await.expect("mysql");
    for sql in [format!("DROP DATABASE IF EXISTS {name}"), format!("CREATE DATABASE {name}")] {
        sqlx::query(sqlx::AssertSqlSafe(sql)).execute(&root).await.unwrap();
    }
    let db = Pool::connect(&format!("{}/{name}", s.mysql.rsplit_once('/').unwrap().0)).await.unwrap();
    for sql in tables {
        sqlx::query(sqlx::AssertSqlSafe(sql.to_string())).execute(&db).await.unwrap();
    }
    db
}

const RUNS: [&str; 4] = [
    "CREATE TABLE writer_runs (id BIGINT UNSIGNED PRIMARY KEY, source VARCHAR(20), status VARCHAR(16) NOT NULL)",
    "CREATE TABLE writer_run_items (id BIGINT UNSIGNED PRIMARY KEY, run_id BIGINT UNSIGNED, draft_id BIGINT UNSIGNED, status VARCHAR(16))",
    "CREATE TABLE description_writer_settings (`key` VARCHAR(255) PRIMARY KEY, `value` LONGTEXT NULL)",
    "CREATE TABLE description_drafts (id BIGINT UNSIGNED PRIMARY KEY, game_id BIGINT UNSIGNED NOT NULL, status VARCHAR(20) NOT NULL, mode VARCHAR(10), stage_running TINYINT UNSIGNED NULL,
        attention_reason VARCHAR(30) NULL, activity LONGTEXT NULL, research LONGTEXT NULL, primary_tag_id BIGINT UNSIGNED NULL, suggested_tag_ids LONGTEXT NULL, check_tag_ids LONGTEXT NULL,
        original_text LONGTEXT NULL, text_step1 LONGTEXT NULL, text_step2 LONGTEXT NULL, final_text LONGTEXT NULL, rating_facts LONGTEXT NULL, meta_title VARCHAR(255) NULL, meta_description TEXT NULL,
        meta_unique TINYINT(1) NOT NULL DEFAULT 0, meta_tags LONGTEXT NULL, finished_at TIMESTAMP NULL, updated_at TIMESTAMP NULL)",
];

#[tokio::test]
async fn regenerates_the_meta_of_a_connected_site_with_its_own_prompt() {
    let Some(s) = servers() else { return };
    let db = database(&s, "wr_sites_meta", &RUNS).await;
    for sql in [
        "CREATE TABLE games (id BIGINT UNSIGNED PRIMARY KEY, name VARCHAR(255), developer_name VARCHAR(255), developer_links LONGTEXT, text LONGTEXT, meta_description TEXT, engine_id BIGINT UNSIGNED)",
        "CREATE TABLE engines (id BIGINT UNSIGNED PRIMARY KEY, name VARCHAR(50), slug VARCHAR(50), deleted_at TIMESTAMP NULL)",
        "CREATE TABLE tags (id BIGINT UNSIGNED PRIMARY KEY, name VARCHAR(50), display_name TEXT, short_name VARCHAR(50), slug VARCHAR(50), sorting INT, deleted_at TIMESTAMP NULL)",
        "CREATE TABLE game_tag (game_id BIGINT UNSIGNED, tag_id BIGINT UNSIGNED)",
        "CREATE TABLE f95_scraped_games (id BIGINT UNSIGNED PRIMARY KEY, game_id BIGINT UNSIGNED, thread_url TEXT, version VARCHAR(50), tags LONGTEXT, prefixes LONGTEXT, developer LONGTEXT, payload LONGTEXT)",
        "INSERT INTO games (id, name) VALUES (1, 'Robot Farm')",
        r#"INSERT INTO description_writer_settings VALUES ('meta_title_prompt', '"Their own title prompt"')"#,
        r#"INSERT INTO description_drafts (id, game_id, status, attention_reason, final_text, rating_facts) VALUES (4, 1, 'attention', 'meta', 'Robots plough the field at night.', '{"name":"Robot Farm"}')"#,
    ] {
        sqlx::query(sql).execute(&db).await.unwrap();
    }
    let ai = MockServer::start().await;
    let description = "Raise a crew of clumsy machines, trade crops with odd neighbours and uncover who keeps switching the power off after dark each week.";
    let chat = |text: &str| ResponseTemplate::new(200).set_body_json(json!({"choices": [{"message": {"content": text}, "finish_reason": "stop"}], "usage": {"prompt_tokens": 5, "completion_tokens": 2}}));
    Mock::given(wiremock::matchers::body_string_contains("Write a meta description.")).respond_with(chat(&format!("\"{description}\""))).expect(1).mount(&ai).await;
    Mock::given(wiremock::matchers::body_string_contains("Their own title prompt")).respond_with(chat("Robot Farm - Strategy")).expect(1).mount(&ai).await;

    let mut home_cfg = home("http://127.0.0.1:1");
    home_cfg.raw["description_writer"]["openai"]["base_url"] = ai.uri().into();
    let at = reqwest::Url::parse(&s.redis).unwrap();
    let mut own = other("http://127.0.0.1:2");
    own["redis"] = json!({"host": at.host_str(), "port": at.port(), "database": 3, "prefix": ""});
    let cfg = Arc::new(Config::beside(own, Path::new("other"), &home_cfg).unwrap());
    let http = reqwest::Client::new();
    let ctx = Ctx {
        db: db.clone(), redis: Redis::connect(&cfg).await.unwrap(), openai: OpenAi::new(http.clone(), &cfg), phrasly: Phrasly::new(http.clone(), &cfg), detector: Detector::new(http.clone(), &cfg),
        laravel: Arc::new(Laravel::new(http, &cfg)), stops: tokio::sync::watch::Sender::new(()), caps: Caps::from_config(&cfg), cfg,
    };

    let done = meta_again::run(&ctx, 4).await.unwrap();
    assert_eq!(done, json!({"meta_title": "Robot Farm - Strategy", "meta_description": description, "problem": null}));
    let now: (String, Option<String>, String, bool) = sqlx::query_as("SELECT status, attention_reason, meta_title, meta_unique FROM description_drafts WHERE id = 4").fetch_one(&db).await.unwrap();
    assert_eq!(now, ("ready".into(), None, "Robot Farm - Strategy".into(), true));

    // Refused before anything is paid for (each answer above is good for one call).
    for (sql, why) in [("UPDATE description_drafts SET status = 'approved'", "approved"), ("UPDATE description_drafts SET status = 'running'", "being written")] {
        sqlx::query(sql).execute(&db).await.unwrap();
        let e = meta_again::run(&ctx, 4).await.unwrap_err();
        assert!(e.to_string().contains(why), "{e}");
    }
    sqlx::query("UPDATE description_drafts SET status = 'ready'").execute(&db).await.unwrap();
    sqlx::query("DELETE FROM description_writer_settings").execute(&db).await.unwrap();
    assert!(meta_again::run(&ctx, 4).await.unwrap_err().to_string().contains("no Meta title prompt of its own"));
}

/// What the review table reads.
const ROWS: [&str; 9] = [
    "CREATE TABLE games (id BIGINT UNSIGNED PRIMARY KEY, name VARCHAR(255), engine_id BIGINT UNSIGNED, published_at TIMESTAMP NULL, deleted_at TIMESTAMP NULL, game_url VARCHAR(250) NOT NULL DEFAULT '/games/x/')",
    "CREATE TABLE engines (id BIGINT UNSIGNED PRIMARY KEY, name VARCHAR(50), slug VARCHAR(50), deleted_at TIMESTAMP NULL)",
    "CREATE TABLE tags (id BIGINT UNSIGNED PRIMARY KEY, name VARCHAR(50), deleted_at TIMESTAMP NULL)",
    "CREATE TABLE game_tag (game_id BIGINT UNSIGNED, tag_id BIGINT UNSIGNED)",
    "CREATE TABLE media (id BIGINT UNSIGNED PRIMARY KEY, model_type VARCHAR(255), model_id BIGINT UNSIGNED, collection_name VARCHAR(50), disk VARCHAR(50), file_name VARCHAR(255), generated_conversions LONGTEXT, order_column INT UNSIGNED NULL)",
    "CREATE TABLE writer_runs (id BIGINT UNSIGNED PRIMARY KEY, source VARCHAR(20), kind VARCHAR(12) NULL, status VARCHAR(16))",
    "CREATE TABLE writer_run_items (id BIGINT UNSIGNED PRIMARY KEY, run_id BIGINT UNSIGNED, draft_id BIGINT UNSIGNED, status VARCHAR(16), stage TINYINT UNSIGNED NULL)",
    "CREATE TABLE description_writer_settings (`key` VARCHAR(255) PRIMARY KEY, `value` LONGTEXT NULL)",
    "CREATE TABLE description_drafts (id BIGINT UNSIGNED PRIMARY KEY, game_id BIGINT UNSIGNED, status VARCHAR(20), stage_running TINYINT UNSIGNED NULL, step TINYINT UNSIGNED NOT NULL DEFAULT 3,
        attention_reason VARCHAR(30) NULL, error TEXT NULL, activity LONGTEXT NULL, text_step1 LONGTEXT NULL, final_text LONGTEXT NULL, edited TINYINT(1) NOT NULL DEFAULT 0, before_approval LONGTEXT NULL,
        ai_after TINYINT UNSIGNED NULL, ai_stale TINYINT(1) NOT NULL DEFAULT 0, ai_classes_after LONGTEXT NULL, rating_3 TINYINT UNSIGNED NULL, meta_title VARCHAR(255) NULL, meta_description TEXT NULL,
        meta_unique TINYINT(1) NOT NULL DEFAULT 0, meta_tags LONGTEXT NULL, tag_research LONGTEXT NULL, banned_hits LONGTEXT NULL, approved_at TIMESTAMP NULL, finished_at TIMESTAMP NULL, created_at TIMESTAMP NULL, updated_at TIMESTAMP NULL)",
];

#[tokio::test]
async fn a_published_text_stays_for_a_week_only_where_approve_publishes() {
    let Some(s) = servers() else { return };
    let db = database(&s, "wr_sites_rows", &ROWS).await;
    for sql in [
        "CREATE TABLE game_holds (game_id BIGINT UNSIGNED, state VARCHAR(20))",
        r"INSERT INTO media (id, model_type, model_id, collection_name, disk, file_name) VALUES (1, 'App\\Models\\Game', 4, 'images', 's3', 'a.jpg')",
        "INSERT INTO games (id, name, engine_id, published_at, deleted_at) VALUES (1, 'New', NULL, UTC_TIMESTAMP(), NULL), (2, 'Old', NULL, UTC_TIMESTAMP(), NULL), (3, 'Waiting', NULL, NULL, NULL), (4, 'Ready', NULL, NULL, NULL), (5, 'Deleted', NULL, UTC_TIMESTAMP(), UTC_TIMESTAMP())",
        "INSERT INTO description_drafts (id, game_id, status, final_text, before_approval, approved_at) VALUES (1, 1, 'approved', 'x', '{}', UTC_TIMESTAMP()), (2, 2, 'approved', 'x', '{}', UTC_TIMESTAMP() - INTERVAL 8 DAY),
            (3, 3, 'approved', 'x', '{}', UTC_TIMESTAMP()), (4, 4, 'ready', 'x', NULL, NULL), (5, 5, 'approved', 'x', '{}', UTC_TIMESTAMP())",
    ] {
        sqlx::query(sql).execute(&db).await.unwrap();
    }
    let home = home("https://home.example.com");
    let theirs = Config::beside(other("https://dolls.example.com"), Path::new("other"), &home).unwrap();
    let mut listed = vec![];
    for cfg in [&theirs, &home] {
        let limits = rows::Limits::read(&db, cfg).await.unwrap();
        let all = rows::all(&db, cfg, &limits).await.unwrap();
        let mut all: Vec<_> = all.iter().map(|r| (r.id, r.status, r.label.clone(), r.can_undo)).collect();
        all.sort();
        listed.push(all);
    }
    assert_eq!(listed[0], [(1, "sent", "Published".to_string(), true), (3, "sent", "Approved, not live".into(), true), (4, "ready", "Ready to publish".into(), false)]);
    assert_eq!(listed[1], [(3, "sent", "Sent to game approval".to_string(), true), (4, "ready", "Ready to send".into(), false)]);
}

#[tokio::test]
async fn a_text_whose_game_cannot_go_live_says_why_where_approve_publishes() {
    let Some(s) = servers() else { return };
    let db = database(&s, "wr_sites_blocked", &ROWS).await;
    for sql in [
        "CREATE TABLE game_holds (game_id BIGINT UNSIGNED, state VARCHAR(20))",
        "INSERT INTO games (id, name, game_url) VALUES (1, 'Fine', '/g/1'), (2, 'No file', '/games2-pending/77'), (3, 'No cover', '/g/3'), (4, 'Held', '/g/4'), (5, 'Cleared', '/g/5'), (6, 'Attention', '/games2-pending/78'), (7, 'Running', '/games2-pending/79')",
        r"INSERT INTO media (id, model_type, model_id, collection_name, disk, file_name) SELECT id, 'App\\Models\\Game', id, IF(id = 3, 'screenshots', 'images'), 's3', 'a.jpg' FROM games",
        "INSERT INTO game_holds VALUES (4, 'kept'), (5, 'cleared')",
        "INSERT INTO description_drafts (id, game_id, status, final_text, ai_after, rating_3, meta_title, meta_unique, meta_tags)
            SELECT id, id, CASE id WHEN 6 THEN 'attention' WHEN 7 THEN 'running' ELSE 'ready' END, REPEAT('word ', 100), 0, 9, 'T', 1,
                '[{\"id\":1,\"name\":\"a\"},{\"id\":2,\"name\":\"b\"},{\"id\":3,\"name\":\"c\"},{\"id\":4,\"name\":\"d\"},{\"id\":5,\"name\":\"e\"},{\"id\":6,\"name\":\"f\"}]' FROM games",
    ] {
        sqlx::query(sql).execute(&db).await.unwrap();
    }
    let home = home("https://home.example.com");
    let theirs = Config::beside(other("https://dolls.example.com"), Path::new("other"), &home).unwrap();
    let mut all = rows::all(&db, &theirs, &rows::Limits::read(&db, &theirs).await.unwrap()).await.unwrap();
    all.sort_by_key(|r| r.id);
    let got: Vec<_> = all.iter().map(|r| (r.id, r.label.as_str(), r.blocked, r.clean)).collect();
    let (file, cannot) = (Some("its game file is not copied yet"), "Can't publish yet");
    assert_eq!(got[..5], [
        (1, "Ready to publish", None, true),
        (2, cannot, file, false),
        (3, cannot, Some("it has no cover image"), false),
        (4, cannot, Some("a report took this game off the site"), false),
        (5, "Ready to publish", None, true),
    ]);
    assert_eq!((got[5].2, got[5].3, got[6].2), (file, false, None), "said once there is a text to approve");

    // The home site's games go to its review, and it has no such table.
    sqlx::query("DROP TABLE game_holds").execute(&db).await.unwrap();
    let ours = rows::all(&db, &home, &rows::Limits::read(&db, &home).await.unwrap()).await.unwrap();
    assert!(ours.iter().all(|r| r.blocked.is_none()));
}

/// The program itself, with one good connected site and one whose file is missing.
#[tokio::test]
async fn a_broken_site_does_not_stop_the_others() {
    let Some(s) = servers() else { return };
    let my = reqwest::Url::parse(&s.mysql).unwrap();
    let at = reqwest::Url::parse(&s.redis).unwrap();
    let dir = std::env::temp_dir().join(format!("wr-sites-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let place = |mut cfg: Value, db: &str, number: i64| {
        cfg["database"] = json!({"host": my.host_str(), "port": my.port(), "database": db, "username": my.username(), "password": my.password()});
        cfg["redis"] = json!({"host": at.host_str(), "port": at.port(), "database": number, "prefix": ""});
        cfg
    };
    for name in ["wr_sites_home", "wr_sites_other"] {
        database(&s, name, &RUNS).await;
    }
    let (file, theirs) = (dir.join("home.json"), dir.join("other.json"));
    std::fs::write(&theirs, place(other("http://127.0.0.1:2"), "wr_sites_other", 8).to_string()).unwrap();
    let mut home_cfg = place(home("http://127.0.0.1:1").raw, "wr_sites_home", 7);
    home_cfg["description_writer"]["runner"]["sites"] = json!([dir.join("missing.json"), theirs]);
    home_cfg["description_writer"]["runner"]["listen"] = Value::Null;
    std::fs::write(&file, home_cfg.to_string()).unwrap();

    let mut redis = vec![];
    for number in [7, 8] {
        let mut c = redis::Client::open(format!("{}/{number}", s.redis.trim_end_matches('/'))).unwrap().get_multiplexed_async_connection().await.unwrap();
        redis::cmd("FLUSHDB").query_async::<()>(&mut c).await.unwrap();
        redis.push(c);
    }
    let mut run = tokio::process::Command::new(env!("CARGO_BIN_EXE_writer-runner")).arg("--config").arg(&file).stdout(std::process::Stdio::piped()).kill_on_drop(true).spawn().unwrap();
    for c in &mut redis {
        let mut beat: Option<String> = None;
        for _ in 0..100 {
            beat = redis::cmd("GET").arg("writer:heartbeat").query_async(c).await.unwrap();
            if beat.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(beat.is_some(), "both sites are served");
        // And both queues are read.
        redis::cmd("LPUSH").arg("writer:cmd").arg(r#"{"v":1,"op":"reload"}"#).query_async::<()>(c).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    for c in &mut redis {
        assert_eq!(redis::cmd("LLEN").arg("writer:cmd").query_async::<i64>(c).await.unwrap(), 0);
        assert_eq!(redis::cmd("LLEN").arg("writer:processing").query_async::<i64>(c).await.unwrap(), 0);
    }
    assert!(tokio::process::Command::new("kill").arg(run.id().unwrap().to_string()).status().await.unwrap().success());
    let ended = tokio::time::timeout(Duration::from_secs(20), run.wait()).await.expect("it stops when told to").unwrap();
    assert!(ended.success(), "{ended}");
    let _ = std::fs::remove_dir_all(dir);
}
