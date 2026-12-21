//! The batch review page (bsfg docs/writer-page-plan.md), served on localhost
//! and reached through Apache on writer. / writer-dev.bestfreesexgames.com.
//!
//! Every route sits behind the login except `/auth`, which is the login:
//! `router()` wraps the rest in one layer, so a route added later cannot be
//! left open by forgetting a check.

pub mod auth;

use crate::config::Config;
use anyhow::Context;
use auth::User;
use axum::extract::{Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Extension, Router};
use html_escape::encode_double_quoted_attribute as attr;
use html_escape::encode_text as text;
use serde::Deserialize;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Shorter is a placeholder or a typo, and whoever guesses it is an admin.
const MIN_SECRET: usize = 32;

pub struct App {
    secret: String,
    /// The Filament page that signs a new link.
    login_url: String,
    in_flight: Arc<AtomicUsize>,
    used: auth::UsedLinks,
}

impl App {
    /// Err says why there is no page, for the log.
    pub fn from_config(cfg: &Config, in_flight: Arc<AtomicUsize>) -> Result<Self, String> {
        let secret = cfg.str("description_writer.runner.secret").ok_or("WRITER_RUNNER_SECRET is not set")?;
        if secret.len() < MIN_SECRET {
            return Err(format!("WRITER_RUNNER_SECRET is shorter than {MIN_SECRET} characters"));
        }
        Ok(Self {
            secret: secret.to_string(),
            login_url: format!("{}/filament-admin/writer-runs", cfg.str("app.url").unwrap_or("").trim_end_matches('/')),
            in_flight,
            used: auth::UsedLinks::default(),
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
        .fallback(|| async { (StatusCode::NOT_FOUND, message("Not found", "There is no such page.", None)) })
        .layer(middleware::from_fn_with_state(app.clone(), signed_in))
        // After the layer, so outside it.
        .route("/auth", get(login))
        .layer(middleware::map_response(private))
        .with_state(app)
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// On every answer: never cached (Cloudflare sits in front), indexed, framed
/// or named to another site.
async fn private(mut res: Response) -> Response {
    let h = res.headers_mut();
    for (k, v) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"),
    ] {
        h.insert(k, HeaderValue::from_static(v));
    }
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
    let n = app.in_flight.load(Ordering::Relaxed);
    page(
        "Content writer",
        &format!(
            "<h1>Content writer</h1><p>You are logged in as <b>{}</b>. The review table goes here next.</p>\
             <p class=\"dim\">{} &middot; writer-runner {}</p>",
            text(&user.name),
            match n {
                0 => "Nothing is being written right now".to_string(),
                1 => "1 game is being written right now".to_string(),
                n => format!("{n} games are being written right now"),
            },
            env!("CARGO_PKG_VERSION"),
        ),
    )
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
