//! The batch review page (bsfg docs/writer-page-plan.md), served on localhost
//! and reached through Apache on writer. / writer-dev.bestfreesexgames.com.
//!
//! Every route sits behind the login except `/auth`, which is the login:
//! `router()` wraps the rest in one layer, so a route added later cannot be
//! left open by forgetting a check.

pub mod auth;
pub mod laravel;
pub mod rows;

use crate::config::Config;
use crate::db::Pool;
use anyhow::Context;
use auth::User;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use html_escape::encode_double_quoted_attribute as attr;
use html_escape::encode_text as text;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

/// Shorter is a placeholder or a typo, and whoever guesses it is an admin.
const MIN_SECRET: usize = 32;

pub struct App {
    secret: String,
    /// The Filament page that signs a new link.
    login_url: String,
    /// default-src 'none' plus this page's own files and the CDN's pictures.
    csp: HeaderValue,
    cfg: Arc<Config>,
    db: Pool,
    laravel: laravel::Laravel,
    used: auth::UsedLinks,
}

impl App {
    /// Err says why there is no page, for the log.
    pub fn new(cfg: Arc<Config>, db: Pool, http: reqwest::Client) -> Result<Self, String> {
        let secret = cfg.str("description_writer.runner.secret").ok_or("WRITER_RUNNER_SECRET is not set")?;
        if secret.len() < MIN_SECRET {
            return Err(format!("WRITER_RUNNER_SECRET is shorter than {MIN_SECRET} characters"));
        }
        // Only the origin: a path here would have to match every file exactly.
        let cdn = cfg.str("media.url").and_then(|u| reqwest::Url::parse(u).ok()).map(|u| u.origin().ascii_serialization()).unwrap_or_default();
        let csp = format!(
            "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' {cdn}; connect-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"
        );
        Ok(Self {
            csp: HeaderValue::from_str(&csp).map_err(|_| "media.url is not a URL")?,
            laravel: laravel::Laravel::new(http, &cfg),
            secret: secret.to_string(),
            login_url: format!("{}/filament-admin/writer-runs", cfg.str("app.url").unwrap_or("").trim_end_matches('/')),
            used: auth::UsedLinks::default(),
            db,
            cfg,
        })
    }
}

pub async fn serve(app: App, addr: &str) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await.with_context(|| format!("listening on {addr}"))?;
    // Only Apache, on this machine, may talk to it: on a public address the
    // page would be open to the world without Cloudflare or HTTPS.
    let local = listener.local_addr()?;
    anyhow::ensure!(local.ip().is_loopback(), "{local} is not a localhost address");
    tracing::info!(addr = %local, "web page up");
    axum::serve(listener, router(Arc::new(app))).await?;
    Ok(())
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/", get(home))
        .route("/app.css", get(|| async { ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], include_str!("app.css")) }))
        .route("/app.js", get(|| async { ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], include_str!("app.js")) }))
        .route("/api/rows", get(list))
        .route("/api/drafts/{id}/text", get(draft_text))
        .route("/api/drafts/{id}/screenshots", get(draft_screenshots))
        .fallback(|| async { (StatusCode::NOT_FOUND, message("Not found", "There is no such page.", None)) })
        .layer(middleware::from_fn_with_state(app.clone(), signed_in))
        // After the layer, so outside it.
        .route("/auth", get(login))
        .layer(middleware::map_response_with_state(app.clone(), private))
        .with_state(app)
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// On every answer: never cached (Cloudflare sits in front), indexed, framed
/// or named to another site.
async fn private(State(app): State<Arc<App>>, mut res: Response) -> Response {
    let h = res.headers_mut();
    for (k, v) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
    ] {
        h.insert(k, HeaderValue::from_static(v));
    }
    h.insert(header::CONTENT_SECURITY_POLICY, app.csp.clone());
    h.insert("x-robots-tag", HeaderValue::from_static("noindex, nofollow"));
    res
}

fn cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| c.trim().strip_prefix(auth::COOKIE)?.strip_prefix('='))
}

async fn signed_in(State(app): State<Arc<App>>, mut req: Request, next: Next) -> Response {
    match cookie(req.headers()).and_then(|c| auth::read_session(&app.secret, c, now())) {
        Some(user) => {
            req.extensions_mut().insert(user);
            next.run(req).await
        }
        None => (StatusCode::UNAUTHORIZED, message("Please log in", "This page opens from the admin.", Some(&app.login_url))).into_response(),
    }
}

#[derive(Deserialize)]
struct Link {
    #[serde(default)]
    token: String,
}

async fn login(State(app): State<Arc<App>>, Query(link): Query<Link>) -> Response {
    let now = now();
    let user = auth::read_link(&app.secret, &link.token, now).filter(|u| app.used.claim(&link.token, u.exp, now));
    let Some(user) = user else {
        // One answer for forged, expired and used: which it was is no help to
        // an admin, who clicks again either way.
        return (StatusCode::FORBIDDEN, message("This link no longer works", "A login link works once, for five minutes.", Some(&app.login_url))).into_response();
    };
    tracing::info!(user = user.uid, "logged in");
    let cookie = format!(
        "{}={}; Path=/; Max-Age={}; Secure; HttpOnly; SameSite=Lax",
        auth::COOKIE,
        auth::session(&app.secret, &user, now),
        auth::SESSION_SECONDS
    );
    // A redirect, so the link leaves the address bar.
    ([(header::SET_COOKIE, cookie)], Redirect::to("/")).into_response()
}

async fn home(State(app): State<Arc<App>>, Extension(user): Extension<User>) -> Html<String> {
    let site = app.cfg.str("app.url").unwrap_or("").trim_end_matches('/');
    Html(
        include_str!("app.html")
            .replace("{{user}}", &text(&user.name))
            .replace("{{site}}", &text(site.split("://").last().unwrap_or(site)))
            .replace("{{admin}}", &attr(&format!("{site}/filament-admin")))
            .replace("{{login}}", &attr(&app.login_url))
            .replace("{{version}}", env!("CARGO_PKG_VERSION")),
    )
}

/// A read that failed: the reason goes to the log, not to the browser.
struct Failed(anyhow::Error);

impl From<anyhow::Error> for Failed {
    fn from(e: anyhow::Error) -> Self {
        Self(e)
    }
}

impl IntoResponse for Failed {
    fn into_response(self) -> Response {
        tracing::error!(error = %format!("{:#}", self.0), "page request failed");
        (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": "The server could not read that. Try again."}))).into_response()
    }
}

/// Every row at once, without the texts: the page filters, sorts and counts
/// in the browser, so its counts are over all of them.
async fn list(State(app): State<Arc<App>>) -> Result<Json<Value>, Failed> {
    let limits = rows::Limits::read(&app.db, &app.cfg).await?;
    let rows = rows::all(&app.db, &app.cfg, &limits).await?;
    Ok(Json(json!({
        "rows": rows,
        "limits": {"target_ai": limits.target_ai, "min_tags": limits.min_tags, "min_words": limits.min_words, "words_ok": limits.words_ok},
    })))
}

/// The text, and Laravel's preview of its tag links. The text still shows when
/// Laravel does not answer.
async fn draft_text(State(app): State<Arc<App>>, Extension(user): Extension<User>, Path(id): Path<u32>) -> Result<Response, Failed> {
    let Some(words) = rows::words(&app.db, id.into()).await? else { return Ok(StatusCode::NOT_FOUND.into_response()) };
    let preview = match app.laravel.get(user.uid, &format!("/api/writer-page/drafts/{id}/links")).await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(draft = id, error = %format!("{e:#}"), "no link preview");
            Value::Null
        }
    };
    Ok(Json(json!({"draft": words, "html": preview["html"], "links": preview["links"]})).into_response())
}

async fn draft_screenshots(State(app): State<Arc<App>>, Path(id): Path<u32>) -> Result<Json<Vec<rows::Shot>>, Failed> {
    Ok(Json(rows::screenshots(&app.db, &app.cfg, id.into()).await?))
}

fn message(title: &str, body: &str, login_url: Option<&str>) -> Html<String> {
    let link = login_url.map(|u| format!("<p><a href=\"{}\">Open it from the admin</a></p>", attr(u))).unwrap_or_default();
    page(title, &format!("<h1>{}</h1><p>{}</p>{link}", text(title), text(body)))
}

fn page(title: &str, body: &str) -> Html<String> {
    Html(format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <title>{}</title><style>{}</style></head><body><main>{body}</main></body></html>",
        text(title),
        include_str!("page.css"),
    ))
}
