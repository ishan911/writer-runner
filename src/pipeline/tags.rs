//! "Research deeper": one paid web search for tags a finished text still misses
//! (bsfg spec/writer-runner.md, "Research deeper"). Not a stage: the draft is not
//! Running, nothing of it is written here, and Laravel turns the names into
//! suggestions (`Actions\ResearchTags`), as it has the last word on tags.

use super::{Ctx, as_list, research_model};
use crate::db;
use crate::providers::StageUsage;
use crate::writer::prompts::{self as p, Fragments};
use crate::writer::settings::Settings;
use serde_json::{Map, Value, json};
use std::time::{Duration, Instant};

/// Tries to tell Laravel, about ten minutes in all: the search is paid for.
const TELLS: u32 = 12;

pub async fn run(ctx: &Ctx, draft_id: i64) {
    let found = match look(ctx, draft_id).await {
        Ok(Some(f)) => f,
        Ok(None) => return tracing::info!(draft = draft_id, "no longer asked for, no search made"),
        Err(e) => {
            tracing::warn!(draft = draft_id, error = %format!("{e:#}"), "looking for more tags failed");
            json!({"error": format!("{e:#}")})
        }
    };
    let path = format!("/api/writer-page/drafts/{draft_id}/found-tags");
    for n in 1..=TELLS {
        match ctx.laravel.post(0, &path, found.clone()).await {
            Ok(v) => return tracing::info!(draft = draft_id, suggested = %v["suggested"], "looked for more tags"),
            Err(e) => tracing::warn!(draft = draft_id, n, error = %format!("{e:#}"), "reporting the tags failed"),
        }
        tokio::time::sleep(Duration::from_secs(5 * u64::from(n)).min(Duration::from_secs(60))).await;
    }
    // The page lets him ask again once the mark is old. The names are in the log.
    tracing::error!(draft = draft_id, %found, "the tags could not be reported");
}

/// None when nobody asks for it any more: the text was rewritten while this
/// waited, or a restart repeats a search that was reported.
async fn look(ctx: &Ctx, draft_id: i64) -> anyhow::Result<Option<Value>> {
    let _turn = ctx.caps.tags.acquire().await?;
    let _research = ctx.caps.research.acquire().await?;
    let _call = ctx.caps.openai.acquire().await?;
    let Some(d) = db::tag_search(&ctx.db, draft_id).await? else { return Ok(None) };

    let game = db::load_game(&ctx.db, d.game_id).await?;
    let our_tags = db::tags(&ctx.db).await?;
    let names: Vec<String> = our_tags.iter().map(|(n, _)| n.clone()).collect();
    // Suggested and removed ones too: not worth finding a second time.
    let known: Vec<String> = our_tags.iter().filter(|(_, id)| game.tag_ids.contains(id) || d.chips.contains(id)).map(|(n, _)| n.clone()).collect();
    let s = Settings::new(&ctx.cfg, db::settings(&ctx.db).await?);
    // A config.json from before this prompt: the search would be paid for and find nothing.
    anyhow::ensure!(!s.prompt("deep_tags").trim().is_empty(), "The runner has no prompt for this yet: run description-writer:export-config and restart it.");
    let f = Fragments(&ctx.cfg);
    let (system, user) = (p::deep_tags_system(&f, &s), p::deep_tags_user(&game, &names, &known, &d.text, d.research.as_ref()));

    let (usage, started, mut searches) = (StageUsage::default(), Instant::now(), 0);
    let answer = ctx.openai.research(&research_model(&s), &system, &user, &usage, |line| searches += i64::from(line.starts_with("Searching:"))).await;
    let mut found = match answer {
        Ok(a) => names_in(&a),
        Err(e) => {
            tracing::warn!(draft = draft_id, error = %e, "the search failed");
            json!({"error": e.to_string()})
        }
    };
    // Also of a failed one: it was sent, so it may be billed.
    found["searches"] = searches.into();
    found["ms"] = (started.elapsed().as_millis() as i64).into();
    found["tokens"] = usage.tokens().map(|t| json!({"prompt": t.prompt, "cached": t.cached, "completion": t.completion})).unwrap_or(Value::Null);
    Ok(Some(found))
}

/// What Laravel's validation takes, whatever the model sent.
fn names_in(answer: &Map<String, Value>) -> Value {
    let list = |k: &str| -> Vec<Value> {
        as_list(answer.get(k).unwrap_or(&Value::Null)).into_iter().filter(|v| v.as_str().is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= 255)).take(300).collect()
    };
    json!({"confirmed": list("tags_confirmed"), "to_check": list("tags_to_check")})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_names() {
        let a = json!({"tags_confirmed": ["Maid", 3, "", null, {"tag": "x"}, "x".repeat(300)], "tags_to_check": "Office"});
        assert_eq!(names_in(a.as_object().unwrap()), json!({"confirmed": ["Maid"], "to_check": ["Office"]}));
        assert_eq!(names_in(&Map::new()), json!({"confirmed": [], "to_check": []}));
    }
}
