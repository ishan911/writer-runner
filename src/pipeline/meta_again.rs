//! "Regenerate meta" for a connected site: a port of bsfg's
//! `Actions\RegenerateMeta`, because such a site makes no AI calls. Two small
//! paid calls on a click, each at most 25 seconds: the page waits for them.

use super::{Ctx, chat_options, meta_title, trim_quotes};
use crate::db;
use crate::php;
use crate::providers::StageUsage;
use crate::web::laravel::Refused;
use crate::writer::prompts::{self as p, Fragments};
use crate::writer::settings::Settings;
use crate::writer::{meta, text::fence_wrap};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::time::Duration;

const PATIENCE: Duration = Duration::from_secs(25);

fn no(why: &str) -> anyhow::Error {
    Refused(why.into()).into()
}

pub async fn run(ctx: &Ctx, draft_id: i64) -> Result<Value> {
    let (words, chips) = free(ctx, draft_id).await?;
    if words.is_empty() {
        bail!(no("There is no text yet to write a meta description from."));
    }
    let draft = db::load_draft(&ctx.db, draft_id).await?.ok_or_else(|| no("It was deleted meanwhile."))?;
    let s = Settings::new(&ctx.cfg, db::settings(&ctx.db).await?);
    if php::trim(&s.prompt("meta_title")).is_empty() {
        bail!(no("This site has no Meta title prompt of its own. Save one first."));
    }
    let primary = db::primary_tag(&ctx.db, &draft).await?;
    let game = db::load_game(&ctx.db, draft.game_id).await?;
    // The facts stage 3 rated against; a draft from before them gets its own.
    let mut facts = if draft.rating_facts.as_object().is_some_and(|f| !f.is_empty()) { draft.rating_facts.clone() } else { p::facts(&game, draft.research.as_ref(), primary.as_deref()) };
    if facts["name"].is_null() {
        facts["name"] = game.name.clone().into();
    }

    let usage = StageUsage::default();
    let system = format!("{}\n\n{}", s.file("meta-from-text"), Fragments(&ctx.cfg).cg("FENCE_RULE"));
    let user = format!(
        "Game name: {}\nVerified facts:\n{}\n\nDescription on the page:\n{}",
        facts["name"].as_str().unwrap_or(""),
        serde_json::to_string_pretty(&facts)?,
        fence_wrap("reference", &words)
    );
    let answer = tokio::time::timeout(PATIENCE, async {
        let _p = ctx.caps.openai.acquire().await?;
        ctx.openai.chat(&system, &user, &chat_options(&s), &usage).await.map_err(anyhow::Error::from)
    });
    let description = match answer.await {
        Ok(Ok(a)) => trim_quotes(&a),
        Ok(Err(e)) => bail!(no(&format!("The AI did not answer: {e}"))),
        Err(_) => bail!(no("The AI did not answer in time. Try again.")),
    };
    if description.is_empty() {
        bail!(no("The AI sent back no meta description. Try again."));
    }

    let title_max = ctx.cfg.int("game_review.meta_title_max", 55).max(1) as usize;
    let title = match tokio::time::timeout(PATIENCE, meta_title(ctx, &s, &draft, &game.name, primary.as_deref(), &chips, &words, title_max, &usage)).await {
        Ok(Ok(t)) => t,
        _ => bail!(no("The AI did not answer in time. Try again.")),
    };

    let problem = match meta::length_problem(&description, s.int("meta_min", 120), ctx.cfg.int("game_review.meta_description_max", 160)) {
        Some(p) => Some(p),
        None => {
            let others = db::meta_others(&ctx.db, draft_id, draft.game_id).await?;
            meta::uniqueness(&description, Some(&words), &others, s.float("meta_similarity_max", 0.5), s.float("meta_vs_text_max", 0.15))
        }
    };
    // It may have been approved, changed or written again while the calls ran.
    if !db::save_meta(&ctx.db, draft_id, &words, &title, &description, problem.is_none()).await? {
        free(ctx, draft_id).await?;
        bail!(no("The text changed while the meta was written. Regenerate it again."));
    }
    let tokens = usage.tokens().map(|t| json!({"prompt": t.prompt, "cached": t.cached, "completion": t.completion}));
    let note = problem.as_ref().map_or("Meta regenerated.".to_string(), |p| format!("Meta description: {p}"));
    db::activity(&ctx.db, draft_id, 1, "note", None, Some(&note), tokens).await;
    Ok(json!({"meta_title": title, "meta_description": description, "problem": problem}))
}

/// The draft's text and tags, when nobody is writing it and it is not approved.
async fn free(ctx: &Ctx, draft_id: i64) -> Result<(String, Value)> {
    let Some(d) = db::meta_draft(&ctx.db, draft_id).await? else { bail!(no("It was deleted meanwhile.")) };
    if matches!(d.status.as_str(), "approved" | "translated") {
        bail!(no("This text is already approved."));
    }
    if d.status == "running" || d.queued {
        bail!(no("This text is being written. Regenerate its meta when it is done."));
    }
    Ok((d.text, d.chips))
}
