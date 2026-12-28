//! Who gets in: the page's login, over HTTP, without a server or a database.

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use serde_json::json;
use std::sync::Arc;
use tower::ServiceExt;
use writer_runner::config::Config;
use writer_runner::web::laravel::Laravel;
use writer_runner::web::sites::{Site, Sites};
use writer_runner::web::{App, auth, router};

const SECRET: &str = "kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk";
/// Made by the PHP in RunnerLink::token (uid 7, "Zoë / Dan", exp 2000000000):
/// the two languages must agree byte for byte.
const FROM_PHP: &str = "eyJ1aWQiOjcsIm5hbWUiOiJab8OrIFwvIERhbiIsImV4cCI6MjAwMDAwMDAwMH0.131f4bce986fb7e4cc4ffb1ce53faa9a0085d0f42b242eee565bcc222d1a82b5";

fn config(secret: &str) -> Config {
    Config {
        raw: json!({
            "version": 1, "app": {"url": "https://dev.example.com/"}, "media": {"url": "https://cdn.example.com/media"},
            "description_writer": {"runner": {"secret": secret}},
        }),
        path: "test".into(),
    }
}

/// No database behind it: a lazy pool connects on the first query, which no
/// test here makes.
fn page(secret: &str) -> Result<App, String> {
    let db = sqlx::mysql::MySqlPoolOptions::new().connect_lazy("mysql://x@127.0.0.1:1/x").unwrap();
    let cfg = Arc::new(config(secret));
    let laravel = Arc::new(Laravel::new(reqwest::Client::new(), &cfg));
    App::new(Arc::new(Sites::new(Site::home(cfg, db, laravel))))
}

fn app() -> axum::Router {
    router(Arc::new(page(SECRET).unwrap()))
}

async fn get(app: &axum::Router, uri: &str, cookie: Option<&str>) -> (StatusCode, HeaderMap, String) {
    let mut req = Request::get(uri);
    if let Some(c) = cookie {
        req = req.header(header::COOKIE, c);
    }
    let res = app.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
    let (parts, body) = res.into_parts();
    let body = axum::body::to_bytes(body, 1 << 20).await.unwrap();
    (parts.status, parts.headers, String::from_utf8(body.to_vec()).unwrap())
}

#[tokio::test]
async fn an_admins_link_logs_in_once() {
    let app = app();
    let url = format!("/auth?token={FROM_PHP}");

    let (status, headers, _) = get(&app, &url, None).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers[header::LOCATION], "/", "the link leaves the address bar");
    let set = headers[header::SET_COOKIE].to_str().unwrap();
    for flag in ["__Host-writer=", "; Path=/", "; Secure", "; HttpOnly", "; SameSite=Lax"] {
        assert!(set.contains(flag), "{flag} missing from {set}");
    }
    let cookie = set.split(';').next().unwrap();

    let (status, headers, body) = get(&app, "/", Some(&format!("other=1; {cookie}"))).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Zoë / Dan") && !body.contains("{{"), "{body}");
    let csp = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(csp.contains("script-src 'self';") && csp.contains("img-src 'self' https://cdn.example.com;"), "{csp}");
    assert!(get(&app, "/app.js", Some(cookie)).await.1[header::CONTENT_TYPE].to_str().unwrap().starts_with("text/javascript"));
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(headers["x-robots-tag"], "noindex, nofollow");

    // The same link again, as read from an access log. In the other letter
    // case too: hex decodes to the same signature.
    assert_eq!(get(&app, &url, None).await.0, StatusCode::FORBIDDEN);
    let (payload, sig) = FROM_PHP.split_once('.').unwrap();
    assert_eq!(get(&app, &format!("/auth?token={payload}.{}", sig.to_uppercase()), None).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn everyone_else_is_refused() {
    let app = app();
    for uri in ["/", "/index.html", "/app.js", "/api/rows", "/api/live", "/api/start", "/api/drafts/1/text", "/api/drafts/1/screenshots", "/api/anything"] {
        let (status, headers, body) = get(&app, uri, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
        assert!(body.contains("https://dev.example.com/filament-admin/writer-runs"), "says where to log in");
        assert_eq!(headers[header::CACHE_CONTROL], "no-store", "a refusal is not cached either");
    }

    let (payload, sig) = FROM_PHP.split_once('.').unwrap();
    // A link is not a cookie, whatever its signature.
    assert_eq!(get(&app, "/", Some(&format!("__Host-writer={FROM_PHP}"))).await.0, StatusCode::UNAUTHORIZED);
    for bad in [String::new(), "x".into(), payload.into(), format!("{payload}."), format!("{payload}.{}", "0".repeat(64)), format!("{}A.{sig}", &payload[..payload.len() - 1])] {
        let (status, headers, _) = get(&app, &format!("/auth?token={bad}"), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{bad}");
        assert!(!headers.contains_key(header::SET_COOKIE));
    }
    assert_eq!(get(&app, "/auth", None).await.0, StatusCode::FORBIDDEN);
    // Another site's secret.
    assert!(auth::read_link(&"z".repeat(40), FROM_PHP, 0).is_none());
}

#[test]
fn links_and_sessions_run_out() {
    let user = auth::read_link(SECRET, FROM_PHP, 1_999_999_999).expect("one second left");
    assert!(auth::read_link(SECRET, FROM_PHP, 2_000_000_000).is_none());

    let now = 1_000_000;
    let cookie = auth::session(SECRET, &user, now);
    assert_eq!(auth::read_session(SECRET, &cookie, now + auth::SESSION_SECONDS - 1).unwrap().uid, 7);
    assert!(auth::read_session(SECRET, &cookie, now + auth::SESSION_SECONDS).is_none());
    assert!(auth::read_link(SECRET, &cookie, now).is_none(), "a cookie is not a link");
}

#[tokio::test]
async fn no_page_without_a_real_secret() {
    for secret in ["", "short"] {
        assert!(page(secret).is_err());
    }
}

#[tokio::test]
async fn listens_on_localhost_only() {
    let e = writer_runner::web::serve(page(SECRET).unwrap(), "0.0.0.0:0").await.unwrap_err();
    assert!(e.to_string().contains("not a localhost address"), "{e}");
}

#[tokio::test]
async fn the_tag_tab_takes_only_its_own_actions_and_an_object() {
    let user = writer_runner::web::auth::User { uid: 7, name: "A".into(), exp: 0 };
    let cookie = format!("{}={}", writer_runner::web::auth::COOKIE, writer_runner::web::auth::session(SECRET, &user, chrono::Utc::now().timestamp()));
    let post = async |uri: &str, body: &str| {
        let req = Request::post(uri).header(header::COOKIE, &cookie).header("x-writer-page", "1").header("x-writer-site", "dev.example.com").header(header::CONTENT_TYPE, "application/json").body(Body::from(body.to_string())).unwrap();
        app().oneshot(req).await.unwrap().status()
    };
    // A body that is not an object used to panic the handler (the nonce is added to it).
    assert_eq!(post("/api/tags/rows", "[]").await, StatusCode::UNPROCESSABLE_ENTITY);
    // Only the tab's own actions are passed on to Laravel.
    assert_eq!(post("/api/tags/publish", "{}").await, StatusCode::NOT_FOUND);
    assert_eq!(post("/api/tags/3/approve", "{}").await, StatusCode::NOT_FOUND);
}
