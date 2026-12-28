//! writer-runner: one process per home site, which also writes for the sites
//! connected to it. Takes stage commands from each over Redis and runs up to its
//! `runner.caps.stages` drafts at once.
//!
//!   writer-runner --site ~/domains/dev.bestfreesexgames.com
//!   writer-runner --site … --once 123 --stage 1 [--claim]

use anyhow::{Context, Result};
use clap::Parser;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::JoinSet;
use writer_runner::config::Config;
use writer_runner::pipeline::{Caps, Ctx};
use writer_runner::providers::detector::Detector;
use writer_runner::providers::openai::OpenAi;
use writer_runner::providers::phrasly::Phrasly;
use writer_runner::redis::{Command, Redis};
use writer_runner::web::laravel::Laravel;
use writer_runner::web::sites::{Site, Sites};
use writer_runner::{db, pipeline, web};

#[derive(Parser, Debug)]
#[command(version, about)]
struct Args {
    /// The Laravel site's base path; config.json is read from
    /// storage/app/private/writer-runner/ under it.
    #[arg(long)]
    site: Option<PathBuf>,
    /// The config.json itself, instead of --site.
    #[arg(long)]
    config: Option<PathBuf>,
    /// Run one stage of one draft, then exit (no queue, no heartbeat).
    #[arg(long)]
    once: Option<i64>,
    #[arg(long, default_value_t = 0)]
    stage: i64,
    /// With --once: claim the stage first (sets the draft Running). Test sites only.
    #[arg(long)]
    claim: bool,
    /// With --once: print stage 1's system and user messages as JSON and exit.
    /// Reads only; no call, no write.
    #[arg(long)]
    prompts: bool,
    /// Serve the web page on this address (127.0.0.1:9412) instead of
    /// `description_writer.runner.listen` in config.json.
    #[arg(long)]
    listen: Option<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    use std::io::IsTerminal;
    tracing_subscriber::fmt()
        // Plain text in the log file systemd appends to; colour on a terminal.
        .with_ansi(std::io::stdout().is_terminal())
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,sqlx=warn".into()))
        .init();
    let args = Args::parse();
    let path = match (&args.config, &args.site) {
        (Some(c), _) => c.clone(),
        (None, Some(s)) => s.join("storage/app/private/writer-runner/config.json"),
        (None, None) => anyhow::bail!("pass --site <laravel base path> or --config <config.json>"),
    };
    let cfg = Arc::new(Config::load(&path)?);
    let http = reqwest::Client::builder().user_agent(concat!("writer-runner/", env!("CARGO_PKG_VERSION"))).build()?;
    let laravel = Arc::new(Laravel::new(http.clone(), &cfg));
    let ctx = open(cfg.clone(), Caps::from_config(&cfg), &http, laravel).await?;

    if let Some(draft) = args.once {
        if args.prompts {
            let i = pipeline::preview_stage1(&ctx, draft).await?;
            println!("{}", serde_json::json!({"system": i.system, "user": i.user}));
            return Ok(());
        }
        if args.claim {
            db::claim(&ctx.db, draft, args.stage).await?;
        }
        pipeline::run(&ctx, draft, args.stage, false, None, true).await;
        return Ok(());
    }
    serve(ctx, http, args.listen).await
}

async fn open(cfg: Arc<Config>, caps: Caps, http: &reqwest::Client, laravel: Arc<Laravel>) -> Result<Arc<Ctx>> {
    let db_max = cfg.int("description_writer.runner.caps.db_connections", 20).max(2) as u32;
    Ok(Arc::new(Ctx {
        db: db::connect(&cfg, db_max).await?,
        redis: Redis::connect(&cfg).await.context("connecting to Redis")?,
        openai: OpenAi::new(http.clone(), &cfg),
        phrasly: Phrasly::new(http.clone(), &cfg),
        detector: Detector::new(http.clone(), &cfg),
        laravel,
        stops: watch::Sender::new(()),
        caps,
        cfg,
    }))
}

/// The page, and one queue loop per site, until SIGTERM. The home site's decides
/// when the program ends in error; a connected site's trouble is its own.
async fn serve(home: Arc<Ctx>, http: reqwest::Client, listen: Option<String>) -> Result<()> {
    let (stop, stopped) = watch::channel(false);
    tokio::spawn(async move {
        shutdown().await;
        stop.send_replace(true);
        // Kept, or everyone who watches it would wake up again.
        std::future::pending::<()>().await;
    });

    let sites = Arc::new(Sites::new(Site::home(home.cfg.clone(), home.db.clone(), home.laravel.clone())));
    // Beside the queue, never in its way: a page that cannot start (no secret,
    // port taken) is logged and the stages run on. It answers until the process
    // ends, so the page also works while a restart waits for stages in flight.
    match web::App::new(sites.clone()) {
        Ok(app) => match listen.as_deref().or(home.cfg.str("description_writer.runner.listen")) {
            Some(addr) => {
                let addr = addr.to_string();
                tokio::spawn(async move {
                    if let Err(e) = web::serve(app, &addr).await {
                        tracing::error!(addr, error = %format!("{e:#}"), "the web page is not running");
                    }
                });
            }
            None => tracing::info!("web page off: no listen address (WRITER_RUNNER_LISTEN)"),
        },
        Err(why) => tracing::info!("web page off: {why}"),
    }

    let mut others = JoinSet::new();
    for path in home.cfg.sites() {
        others.spawn(keep(path, home.clone(), http.clone(), sites.clone(), stopped.clone()));
    }
    work(home, &sites.home, stopped).await?;
    while others.join_next().await.is_some() {}
    tracing::info!("stopped");
    Ok(())
}

/// How long a connected site that is away, or set up wrong, is left alone.
const AGAIN: Duration = Duration::from_secs(60);

/// A connected site, for as long as the program runs. Its file is read again on
/// each try, so correcting it needs no restart, which would hold up the others.
async fn keep(path: PathBuf, home: Arc<Ctx>, http: reqwest::Client, sites: Arc<Sites>, mut stop: watch::Receiver<bool>) {
    loop {
        if let Err(e) = connected(&path, &home, &http, &sites, stop.clone()).await {
            tracing::error!(file = %path.display(), error = %format!("{e:#}"), "a connected site is not running, trying again in a minute");
        }
        if *stop.borrow() {
            return;
        }
        tokio::select! {
            _ = tokio::time::sleep(AGAIN) => {}
            _ = stop.wait_for(|s| *s) => return,
        }
    }
}

async fn connected(path: &Path, home: &Arc<Ctx>, http: &reqwest::Client, sites: &Sites, stop: watch::Receiver<bool>) -> Result<()> {
    let cfg = Arc::new(Config::connected(path, &home.cfg)?);
    let laravel = Arc::new(Laravel::connected(http.clone(), &cfg, home.laravel.clone()));
    let ctx = open(cfg.clone(), Caps::beside(&cfg, &home.caps, &home.cfg), http, laravel).await?;
    let site = Arc::new(Site::connected(ctx.clone()));
    // Before its queue is touched: this is what finds two sites on one queue.
    sites.connect(site.clone()).map_err(anyhow::Error::msg)?;
    let done = work(ctx, &site, stop).await;
    sites.disconnect(&site.name);
    done
}

/// One site's queue loop: commands in, one task per command, until told to stop;
/// then no new commands, and the stages in flight finish (their calls are paid
/// for already). systemd's TimeoutStopSec covers the longest stage.
async fn work(ctx: Arc<Ctx>, site: &Site, mut stop: watch::Receiver<bool>) -> Result<()> {
    // Its own connection: BRPOPLPUSH blocks the connection it runs on, and the
    // shared one carries every stage's live-buffer writes.
    let queue = Redis::connect_blocking(&ctx.cfg).await?;
    let orphans = requeue_orphans(&ctx, &queue).await?;
    tracing::info!(site = site.name, orphans, version = env!("CARGO_PKG_VERSION"), "writer-runner started");

    let in_flight = Arc::new(AtomicUsize::new(0));
    let beat = {
        let (redis, n) = (ctx.redis.clone(), in_flight.clone());
        tokio::spawn(async move {
            loop {
                if let Err(e) = redis.heartbeat(n.load(Ordering::Relaxed)).await {
                    tracing::warn!(error = %e, "heartbeat failed");
                }
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        })
    };
    site.resume().await;

    let mut tasks = JoinSet::new();
    loop {
        // Reap finished tasks so the set does not grow without bound.
        while tasks.try_join_next().is_some() {}
        let next = tokio::select! {
            _ = stop.wait_for(|s| *s) => break,
            n = queue.next_command(Duration::from_secs(5)) => n,
        };
        let (raw, cmd) = match next {
            Ok(Some(c)) => c,
            Ok(None) => continue,
            Err(e) => {
                tracing::error!(error = %e, "reading the command queue failed");
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        let Some(cmd) = cmd.filter(|c| c.v == 1) else {
            tracing::warn!(raw, "not a v1 command, dropped");
            let _ = queue.ack(&raw).await;
            continue;
        };
        match cmd.op.as_str() {
            "run_stage" => {
                let (Some(draft), Some(stage)) = (cmd.draft_id, cmd.stage) else {
                    tracing::warn!(raw, "run_stage without draft_id or stage, dropped");
                    let _ = queue.ack(&raw).await;
                    continue;
                };
                let (ctx, n) = (ctx.clone(), in_flight.clone());
                n.fetch_add(1, Ordering::Relaxed);
                tasks.spawn(async move {
                    pipeline::run(&ctx, draft, stage, cmd.fresh, cmd.run_id, false).await;
                    // Acknowledged only when the chain is over, so a crash
                    // leaves it to requeue_orphans. On the shared connection:
                    // the queue's is blocked in BRPOPLPUSH most of the time.
                    let _ = ctx.redis.ack(&raw).await;
                    n.fetch_sub(1, Ordering::Relaxed);
                });
            }
            "research_tags" => {
                let Some(draft) = cmd.draft_id else {
                    tracing::warn!(raw, "research_tags without draft_id, dropped");
                    let _ = queue.ack(&raw).await;
                    continue;
                };
                let (ctx, n) = (ctx.clone(), in_flight.clone());
                n.fetch_add(1, Ordering::Relaxed);
                tasks.spawn(async move {
                    pipeline::tags::run(&ctx, draft).await;
                    let _ = ctx.redis.ack(&raw).await;
                    n.fetch_sub(1, Ordering::Relaxed);
                });
            }
            // One tag footer text, claimed by Laravel (TagTextWriter::claim).
            "write_tag" => {
                let (Some(id), Some(token), Some(from)) = (cmd.tag_text_id, cmd.token.clone(), cmd.from.clone()) else {
                    tracing::warn!(raw, "write_tag without tag_text_id, token or from, dropped");
                    let _ = queue.ack(&raw).await;
                    continue;
                };
                let (ctx, n) = (ctx.clone(), in_flight.clone());
                n.fetch_add(1, Ordering::Relaxed);
                tasks.spawn(async move {
                    pipeline::tag_text::run(&ctx, id, &token, &from, cmd.fresh).await;
                    let _ = ctx.redis.ack(&raw).await;
                    n.fetch_sub(1, Ordering::Relaxed);
                });
            }
            op @ ("pause_run" | "resume_run" | "cancel_run") => {
                let status = match op {
                    "pause_run" => "paused",
                    "resume_run" => "running",
                    _ => "cancelled",
                };
                match cmd.run_id {
                    Some(run) => match db::set_run_status(&ctx.db, run, status).await {
                        Ok(n) => {
                            tracing::info!(run, status, changed = n, "run status");
                            ctx.stops.send_replace(());
                        }
                        Err(e) => tracing::error!(run, error = %e, "run status change failed"),
                    },
                    None => tracing::warn!(op, "no run_id"),
                }
                let _ = queue.ack(&raw).await;
            }
            // config.json changes only on deploy, which restarts the
            // service; settings and prompts are read per stage already.
            "reload" => {
                tracing::info!("reload: settings are read per stage; restart the service to load a new config.json");
                let _ = queue.ack(&raw).await;
            }
            other => {
                tracing::warn!(op = other, "unknown op, dropped");
                let _ = queue.ack(&raw).await;
            }
        }
    }

    tracing::info!(site = site.name, in_flight = in_flight.load(Ordering::Relaxed), "stopping: finishing the stages in flight");
    while tasks.join_next().await.is_some() {}
    beat.abort();
    Ok(())
}

/// Commands the last process took and never finished. A chained command
/// may have moved on since it was pushed, so it is rewritten to the stage
/// the draft is claimed on now; a draft no longer Running is dropped.
async fn requeue_orphans(ctx: &Ctx, queue: &Redis) -> Result<usize> {
    let mut kept = vec![];
    for raw in queue.take_orphans().await? {
        let Some(c) = serde_json::from_str::<Command>(&raw).ok() else { continue };
        if c.op == "research_tags" {
            // It looks for its mark itself, so a reported one is not paid again.
            kept.push(c);
            continue;
        }
        if c.op == "write_tag" {
            // Still claimed by this run: go on from where it got to.
            if let (Some(id), Some(token), Some(from)) = (c.tag_text_id, c.token.clone(), c.from.clone())
                && pipeline::tag_text::still_claimed(&ctx.db, id, &token).await?
            {
                let from = pipeline::tag_text::resume_from(&ctx.db, id, &from).await?;
                kept.push(Command { from: Some(from), ..c });
            }
            continue;
        }
        if c.op != "run_stage" {
            continue;
        }
        if let Some(d) = db::load_draft(&ctx.db, c.draft_id.unwrap_or(0)).await? {
            if d.status == "running" && d.stage_running.is_some() {
                kept.push(Command { stage: d.stage_running, fresh: c.fresh && d.stage_running == c.stage, ..c });
            }
        }
    }
    // Newest first onto the consuming end, so the oldest runs first.
    for c in kept.iter().rev() {
        queue.push_front(&serde_json::to_string(c)?).await?;
    }
    Ok(kept.len())
}

async fn shutdown() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {
            _ = term.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}
