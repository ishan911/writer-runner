//! The batch review page (bsfg docs/writer-page-plan.md), served on localhost
//! and reached through Apache on writer. / writer-dev.bestfreesexgames.com.
//!
//! Every route sits behind the login except `/auth`, which is the login:
//! `router()` wraps the rest in one layer, so a route added later cannot be
//! left open by forgetting a check.
//!
//! Every `/api` route is for one site, which the request names (`for_site`).
//! None is guessed: a click meant for one site must never land on another.

pub mod auth;
pub mod batch;
pub mod laravel;
pub mod rows;
pub mod sites;

use crate::config::MIN_SECRET;
use crate::pipeline::meta_again;
use anyhow::Context;
use auth::User;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use html_escape::encode_double_quoted_attribute as attr;
use html_escape::encode_text as text;
use futures::Stream;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sites::{Site, Sites};
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

pub struct App {
    secret: String,
    /// The Filament page that signs a new link.
    login_url: String,
    sites: Arc<Sites>,
    used: auth::UsedLinks,
}

impl App {
    /// Err says why there is no page, for the log.
    pub fn new(sites: Arc<Sites>) -> Result<Self, String> {
        let secret = sites.home.cfg.str("description_writer.runner.secret").ok_or("WRITER_RUNNER_SECRET is not set")?;
        if secret.len() < MIN_SECRET {
            return Err(format!("WRITER_RUNNER_SECRET is shorter than {MIN_SECRET} characters"));
        }
        Ok(Self {
            secret: secret.to_string(),
            login_url: format!("{}/filament-admin/writer-runs", sites.home.url()),
            used: auth::UsedLinks::default(),
            sites,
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
    let api = Router::new()
        .route("/api/rows", get(list))
        .route("/api/live", get(live))
        .route("/api/start", get(start))
        .route("/api/games", post(games))
        .route("/api/runs", post(generate))
        .route("/api/runs/{id}/stop", post(stop))
        .route("/api/drafts/regenerate", post(regenerate))
        .route("/api/drafts/approve", post(approve))
        .route("/api/drafts/undo", post(undo))
        .route("/api/drafts/delete", post(delete))
        .route("/api/drafts/deeper", post(deeper))
        .route("/api/drafts/{id}/tag", post(tag))
        .route("/api/drafts/{id}/meta", post(regenerate_meta))
        .route("/api/drafts/{id}/links", post(add_links))
        .route("/api/prompts", get(prompts).post(save_prompt))
        .route("/api/phrasly", get(phrasly).post(save_phrasly))
        .route("/api/sites", post(add_site))
        .route("/api/tags/{action}", post(tags))
        .route("/api/tags/{id}/{action}", post(tag_one))
        .route("/api/drafts/{id}/text", get(draft_text))
        .route("/api/drafts/{id}/screenshots", get(draft_screenshots))
        .route_layer(middleware::from_fn_with_state(app.clone(), for_site));
    Router::new()
        .route("/", get(home))
        .route("/app.css", get(|| async { ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], include_str!("app.css")) }))
        .route("/app.js", get(|| async { ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], include_str!("app.js")) }))
        .route("/tags.js", get(|| async { ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], include_str!("tags.js")) }))
        .route("/phrasly.js", get(|| async { ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], include_str!("phrasly.js")) }))
        .merge(api)
        .fallback(|| async { (StatusCode::NOT_FOUND, message("Not found", "There is no such page.", None)) })
        .layer(middleware::from_fn(own_page))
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
    h.insert(header::CONTENT_SECURITY_POLICY, app.sites.csp());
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

/// A change only from this page. SameSite=Lax still sends the cookie on a post
/// from another bestfreesexgames.com subdomain; a header of our own cannot be
/// set from another origin without a CORS answer, which is never given here.
async fn own_page(req: Request, next: Next) -> Response {
    let ours = req.headers().contains_key("x-writer-page")
        && req.headers().get("sec-fetch-site").is_none_or(|v| v == "same-origin");
    if req.method().is_safe() || ours {
        return next.run(req).await;
    }
    (StatusCode::FORBIDDEN, Json(json!({"error": "Only the writer page can do this."}))).into_response()
}

/// The site a request is for: a header, or for the event stream, which cannot
/// send one, `?site=`.
async fn for_site(State(app): State<Arc<App>>, mut req: Request, next: Next) -> Response {
    let named = req.headers().get("x-writer-site").and_then(|v| v.to_str().ok()).map(str::to_string);
    let named = named.or_else(|| {
        let asked = Query::<HashMap<String, String>>::try_from_uri(req.uri()).ok()?;
        (req.uri().path() == "/api/live").then(|| asked.get("site").cloned()).flatten()
    });
    let (status, why) = match named.as_deref().map(|n| app.sites.find(n)) {
        Some(Some(site)) => {
            req.extensions_mut().insert(site);
            return next.run(req).await;
        }
        Some(None) => (StatusCode::NOT_FOUND, "This site is not connected right now. Try again in a minute, or pick another."),
        // A page from before there were several.
        None => (StatusCode::BAD_REQUEST, "Reload this page: it is out of date."),
    };
    (status, Json(json!({"error": why}))).into_response()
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

#[derive(Deserialize)]
struct Pick {
    site: Option<String>,
}

async fn home(State(app): State<Arc<App>>, Extension(user): Extension<User>, Query(pick): Query<Pick>) -> Response {
    let site = match pick.site {
        None => app.sites.home.clone(),
        Some(name) => match app.sites.find(&name) {
            Some(site) => site,
            None => {
                let body = format!("<h1>Not connected</h1><p>{} cannot be written for right now.</p><p><a href=\"/\">Open {}</a></p>", text(&name), text(&app.sites.home.name));
                return (StatusCode::NOT_FOUND, page("Not connected", &body)).into_response();
            }
        },
    };
    let link = |name: &str| site.link(name).unwrap_or_default();
    let nav: String = [("approval", "Game approval &rarr;"), ("settings", "Writer settings"), ("admin", "Admin")]
        .iter()
        .filter_map(|(name, label)| Some(format!("<a class=\"to-{name}\" href=\"{}\">{label}</a>", attr(&site.link(name)?))))
        .collect();
    let lacks: Vec<&str> = [("tags", "no-tags"), ("vote", "no-vote")].iter().filter(|(f, _)| !site.has(f)).map(|(_, class)| *class).collect();
    Html(
        include_str!("app.html")
            // The names people chose go in last: nothing in them is a {{place}} to fill.
            .replace("{{nav}}", &nav)
            .replace("{{lacks}}", &lacks.join(" "))
            .replace("{{connected}}", if site.cfg.is_connected() { "1" } else { "" })
            .replace("{{publish}}", if site.cfg.publishes() { "1" } else { "" })
            .replace("{{sent}}", if site.cfg.publishes() { "Published" } else { "Sent to game approval" })
            .replace("{{version}}", env!("CARGO_PKG_VERSION"))
            .replace("{{login}}", &attr(&app.login_url))
            .replace("{{game}}", &attr(&link("game")))
            .replace("{{draft}}", &attr(&link("draft")))
            .replace("{{site}}", &attr(&site.name))
            .replace("{{url}}", &attr(site.url()))
            .replace("{{user}}", &text(&user.name)),
    )
    .into_response()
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
        if let Some(no) = self.0.downcast_ref::<laravel::Refused>() {
            return (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"error": no.0}))).into_response();
        }
        tracing::error!(error = %format!("{:#}", self.0), "page request failed");
        (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": "The server could not do that. Try again."}))).into_response()
    }
}

/// Every row at once, without the texts: the page filters, sorts and counts
/// in the browser, so its counts are over all of them.
async fn list(Extension(site): Extension<Arc<Site>>) -> Result<Json<Value>, Failed> {
    let limits = rows::Limits::read(&site.db, &site.cfg).await?;
    let rows = rows::all(&site.db, &site.cfg, &limits).await?;
    Ok(Json(json!({
        "rows": rows,
        "limits": {"target_ai": limits.target_ai, "min_tags": limits.min_tags, "min_words": limits.min_words, "words_ok": limits.words_ok, "meta_min": limits.meta_min, "meta_max": limits.meta_max},
    })))
}

/// The text with its tag links: those added, or Laravel's preview (`linked` false;
/// null from a site that cannot add them). The text still shows when
/// Laravel does not answer.
async fn draft_text(Extension(site): Extension<Arc<Site>>, Extension(user): Extension<User>, Path(id): Path<u32>) -> Result<Response, Failed> {
    let Some(words) = rows::words(&site.db, id.into()).await? else { return Ok(StatusCode::NOT_FOUND.into_response()) };
    let preview = match site.laravel.get(&user, &format!("/api/writer-page/drafts/{id}/links")).await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(draft = id, error = %format!("{e:#}"), "no link preview");
            Value::Null
        }
    };
    Ok(Json(json!({"draft": words, "html": preview["html"], "links": preview["links"], "linked": preview["linked"]})).into_response())
}

async fn draft_screenshots(Extension(site): Extension<Arc<Site>>, Path(id): Path<u32>) -> Result<Json<Vec<rows::Shot>>, Failed> {
    Ok(Json(rows::screenshots(&site.db, &site.cfg, id.into()).await?))
}

/// The list of sites is the home site's, whichever is being written for.
async fn start(State(app): State<Arc<App>>, Extension(site): Extension<Arc<Site>>, Extension(user): Extension<User>) -> Result<Json<Value>, Failed> {
    let mut start = site.laravel.get(&user, "/api/writer-page/start").await?;
    let theirs = if site.cfg.is_connected() { site.laravel.me(&user).await?["sites"].take() } else { start["sites"].take() };
    start["sites"] = app.sites.list(&theirs);
    Ok(Json(start))
}

#[derive(Deserialize)]
struct Search {
    list: String,
    #[serde(default)]
    search: String,
}

async fn games(Extension(site): Extension<Arc<Site>>, Extension(user): Extension<User>, Json(q): Json<Search>) -> Result<Json<Value>, Failed> {
    Ok(Json(site.laravel.post(&user, "/api/writer-page/games", json!({"list": q.list, "search": q.search})).await?))
}

#[derive(Deserialize)]
struct Generate {
    count: Option<u32>,
    #[serde(default)]
    games: Vec<u32>,
    #[serde(default)]
    confirmed: bool,
}

/// Paid work: Laravel checks who, how many and which, and opens the batch.
async fn generate(Extension(site): Extension<Arc<Site>>, Extension(user): Extension<User>, Json(g): Json<Generate>) -> Result<Json<Value>, Failed> {
    paid(&site, &user, "/api/writer-page/runs", json!({"count": g.count, "games": g.games, "confirmed": g.confirmed})).await
}

#[derive(Deserialize)]
struct Drafts {
    drafts: Vec<u32>,
    /// Regenerate: the cost was shown.
    #[serde(default)]
    confirmed: bool,
    /// Approve: that it is not clean was shown.
    #[serde(default)]
    anyway: bool,
}

async fn regenerate(Extension(site): Extension<Arc<Site>>, Extension(user): Extension<User>, Json(d): Json<Drafts>) -> Result<Json<Value>, Failed> {
    paid(&site, &user, "/api/writer-page/drafts/regenerate", json!({"drafts": d.drafts, "confirmed": d.confirmed})).await
}

async fn paid(site: &Site, user: &User, path: &str, body: Value) -> Result<Json<Value>, Failed> {
    let run = site.laravel.post(user, path, body).await?;
    let id = run["run"].as_i64().context("no run in Laravel's answer")?;
    tracing::info!(site = site.name, run = id, total = %run["total"], user = user.uid, path, "batch opened");
    // Not in this request: it goes on for as long as games wait for a slot. A
    // rewrite that joined a batch may be the second to fill it, which is safe:
    // Laravel starts each game once, and the first may just have finished.
    tokio::spawn(batch::fill(site.laravel.clone(), id));
    Ok(Json(run))
}

async fn approve(Extension(site): Extension<Arc<Site>>, Extension(user): Extension<User>, Json(d): Json<Drafts>) -> Result<Json<Value>, Failed> {
    each(&site, &user, "approve", json!({"drafts": d.drafts, "anyway": d.anyway})).await
}

async fn undo(Extension(site): Extension<Arc<Site>>, Extension(user): Extension<User>, Json(d): Json<Drafts>) -> Result<Json<Value>, Failed> {
    each(&site, &user, "undo", json!({"drafts": d.drafts})).await
}

async fn delete(Extension(site): Extension<Arc<Site>>, Extension(user): Extension<User>, Json(d): Json<Drafts>) -> Result<Json<Value>, Failed> {
    each(&site, &user, "delete", json!({"drafts": d.drafts})).await
}

/// Paid: one search per draft, which Laravel hands to this program's queue.
async fn deeper(Extension(site): Extension<Arc<Site>>, Extension(user): Extension<User>, Json(d): Json<Drafts>) -> Result<Json<Value>, Failed> {
    each(&site, &user, "deeper", json!({"drafts": d.drafts})).await
}

/// {done: [id], refused: [{id, game, why}]}, as Laravel answers it.
async fn each(site: &Site, user: &User, what: &str, body: Value) -> Result<Json<Value>, Failed> {
    let res = site.laravel.post(user, &format!("/api/writer-page/drafts/{what}"), body).await?;
    tracing::info!(site = site.name, what, user = user.uid, done = %res["done"], refused = res["refused"].as_array().map_or(0, Vec::len), "drafts");
    Ok(Json(res))
}

#[derive(Deserialize)]
struct Tag {
    tag: u32,
    accept: bool,
}

async fn tag(Extension(site): Extension<Arc<Site>>, Extension(user): Extension<User>, Path(id): Path<u32>, Json(t): Json<Tag>) -> Result<Json<Value>, Failed> {
    Ok(Json(site.laravel.post(&user, &format!("/api/writer-page/drafts/{id}/tag"), json!({"tag": t.tag, "accept": t.accept})).await?))
}

/// "Add tag links" in the text's pop-up: kept on the draft, sent by Approve.
async fn add_links(Extension(site): Extension<Arc<Site>>, Extension(user): Extension<User>, Path(id): Path<u32>) -> Result<Json<Value>, Failed> {
    Ok(Json(site.laravel.post(&user, &format!("/api/writer-page/drafts/{id}/links"), json!({})).await?))
}

/// "Regenerate meta" in the Meta pop-up: Laravel's RegenerateMeta, one paid
/// call on the click (owner, 2026-12-26).
async fn regenerate_meta(Extension(site): Extension<Arc<Site>>, Extension(user): Extension<User>, Path(id): Path<u32>) -> Result<Json<Value>, Failed> {
    if let Some(ctx) = &site.ctx {
        // It makes no AI calls itself. In a task of its own: closing the page must
        // not drop a call that is paid for.
        site.laravel.may(&user).await?;
        let ctx = ctx.clone();
        tracing::info!(site = site.name, draft = id, user = user.uid, "meta asked");
        return Ok(Json(tokio::spawn(async move { meta_again::run(&ctx, id.into()).await }).await.context("writing the meta")??));
    }
    Ok(Json(site.laravel.post(&user, &format!("/api/writer-page/drafts/{id}/meta"), json!({})).await?))
}

async fn prompts(Extension(site): Extension<Arc<Site>>, Extension(user): Extension<User>) -> Result<Json<Value>, Failed> {
    Ok(Json(site.laravel.get(&user, "/api/writer-page/prompts").await?))
}

#[derive(Deserialize)]
struct Prompt {
    key: String,
    text: String,
    version: u32,
}

async fn save_prompt(Extension(site): Extension<Arc<Site>>, Extension(user): Extension<User>, Json(p): Json<Prompt>) -> Result<Json<Value>, Failed> {
    let saved = site.laravel.post(&user, "/api/writer-page/prompts", json!({"key": p.key, "text": p.text, "version": p.version})).await?;
    tracing::info!(site = site.name, prompt = p.key, version = %saved["version"], user = user.uid, "prompt saved");
    Ok(Json(saved))
}

/// Phrasly's settings, read and saved by Laravel (its rules and wording), so
/// this panel and Writer settings in the admin always show the same values.
async fn phrasly(Extension(site): Extension<Arc<Site>>, Extension(user): Extension<User>) -> Result<Json<Value>, Failed> {
    Ok(Json(site.laravel.get(&user, "/api/writer-page/phrasly").await?))
}

async fn save_phrasly(Extension(site): Extension<Arc<Site>>, Extension(user): Extension<User>, Json(body): Json<Map<String, Value>>) -> Result<Json<Value>, Failed> {
    let keep = ["mode", "sentence_length", "cleaner_grammar", "proofread"];
    let body: Map<String, Value> = body.into_iter().filter(|(k, _)| keep.contains(&k.as_str())).collect();
    let saved = site.laravel.post(&user, "/api/writer-page/phrasly", Value::Object(body)).await?;
    tracing::info!(settings = %saved["settings"], user = user.uid, "phrasly settings saved");
    Ok(Json(saved))
}

async fn add_site(State(app): State<Arc<App>>, Extension(user): Extension<User>, Json(body): Json<Value>) -> Result<Json<Value>, Failed> {
    let mut added = app.sites.home.laravel.post(&user, "/api/writer-page/sites", json!({"site": body["site"]})).await?;
    added["sites"] = app.sites.list(&added["sites"]);
    Ok(Json(added))
}

/// The Tag footer text tab: every change is Laravel's (bsfg
/// spec/tag-text-writer.md), which hands the writing back to this program's
/// queue (`write_tag`). Only these actions pass; Laravel checks the rest.
const TAG_ACTIONS: [&str; 7] = ["rows", "import", "run", "rerun", "done", "delete", "export"];
const TAG_ROW_ACTIONS: [&str; 2] = ["regenerate", "edit"];

async fn tags(Extension(site): Extension<Arc<Site>>, Extension(user): Extension<User>, Path(action): Path<String>, Json(body): Json<Map<String, Value>>) -> Result<Response, Failed> {
    if !TAG_ACTIONS.contains(&action.as_str()) || !site.has("tags") {
        return Ok(StatusCode::NOT_FOUND.into_response());
    }
    // An object only (axum answers 422 to anything else): the signature's nonce goes into it.
    let res = site.laravel.post(&user, &format!("/api/writer-page/tags/{action}"), Value::Object(body)).await?;
    if action != "rows" && action != "export" {
        tracing::info!(action, user = user.uid, answer = %short(&res), "tags");
    }
    Ok(Json(res).into_response())
}

async fn tag_one(Extension(site): Extension<Arc<Site>>, Extension(user): Extension<User>, Path((id, action)): Path<(u32, String)>, Json(body): Json<Map<String, Value>>) -> Result<Response, Failed> {
    if !TAG_ROW_ACTIONS.contains(&action.as_str()) || !site.has("tags") {
        return Ok(StatusCode::NOT_FOUND.into_response());
    }
    let res = site.laravel.post(&user, &format!("/api/writer-page/tags/{id}/{action}"), Value::Object(body)).await?;
    if action == "regenerate" {
        tracing::info!(tag_text = id, user = user.uid, "tag regenerate asked");
    }
    Ok(Json(res).into_response())
}

/// Counts for the log, never the texts.
fn short(v: &Value) -> String {
    match v {
        Value::Object(m) => m.iter().filter(|(_, v)| v.is_number()).map(|(k, v)| format!("{k}={v}")).chain(m.get("done").and_then(Value::as_array).map(|a| format!("done={}", a.len()))).collect::<Vec<_>>().join(" "),
        _ => String::new(),
    }
}

async fn stop(Extension(site): Extension<Arc<Site>>, Extension(user): Extension<User>, Path(id): Path<u32>) -> Result<Json<Value>, Failed> {
    tracing::info!(site = site.name, run = id, user = user.uid, "stop asked");
    Ok(Json(site.laravel.post(&user, &format!("/api/writer-page/runs/{id}/stop"), json!({})).await?))
}

/// How often an open page's changes are looked for.
const TICK: Duration = Duration::from_secs(2);
/// An open page asks again after this, which is when a login that has run out
/// is noticed.
const STREAM_TICKS: u32 = 900;

/// The rows that changed and how far the batch is, pushed to the page. The
/// first message holds every row, so nothing between the page's own load and
/// this is missed.
async fn live(Extension(site): Extension<Arc<Site>>) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    struct Seen {
        site: Arc<Site>,
        rows: HashMap<i64, rows::Row>,
        mark: String,
        batch: Option<batch::Batch>,
        tick: u32,
    }
    let seen = Seen { site, rows: HashMap::new(), mark: String::new(), batch: None, tick: 0 };
    let changes = futures::stream::unfold(seen, |mut s| async move {
        while s.tick < STREAM_TICKS {
            if s.tick > 0 {
                tokio::time::sleep(TICK).await;
            }
            s.tick += 1;
            match changes(&s.site, &mut s.rows, &mut s.mark, &mut s.batch).await {
                Ok(Some(v)) => return Some((Ok(Event::default().data(v.to_string())), s)),
                Ok(None) => {}
                Err(e) => tracing::warn!(error = %format!("{e:#}"), "live rows failed"),
            }
        }
        None
    });
    // Under Cloudflare's 100 seconds of silence.
    Sse::new(changes).keep_alive(KeepAlive::new().interval(Duration::from_secs(20)))
}

async fn changes(site: &Site, known: &mut HashMap<i64, rows::Row>, mark: &mut String, last: &mut Option<batch::Batch>) -> anyhow::Result<Option<Value>> {
    let batch = batch::current(&site.db, &site.cfg).await?;
    let now = rows::mark(&site.db).await?;
    let (mut changed, mut gone) = (vec![], vec![]);
    if now.is_none() || now.as_deref() != Some(mark.as_str()) {
        *mark = now.unwrap_or_default();
        let limits = rows::Limits::read(&site.db, &site.cfg).await?;
        let mut all: HashMap<i64, rows::Row> = rows::all(&site.db, &site.cfg, &limits).await?.into_iter().map(|r| (r.id, r)).collect();
        gone = known.keys().filter(|id| !all.contains_key(id)).copied().collect();
        known.retain(|id, _| all.contains_key(id));
        for (id, r) in all.drain() {
            if known.get(&id) != Some(&r) {
                changed.push(serde_json::to_value(&r)?);
                known.insert(id, r);
            }
        }
    }
    if changed.is_empty() && gone.is_empty() && *last == batch {
        return Ok(None);
    }
    let out = json!({"rows": changed, "gone": gone, "batch": batch});
    *last = batch;
    Ok(Some(out))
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
