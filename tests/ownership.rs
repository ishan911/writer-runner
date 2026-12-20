//! A stage's writes land only while the draft is still Running on that stage
//! (db::Lost). Needs MySQL, so it runs only with WR_TEST_MYSQL_URL set, e.g.
//!   docker run -d --rm -p 33306:3306 -e MYSQL_ROOT_PASSWORD=t -e MYSQL_DATABASE=t mysql:8
//!   WR_TEST_MYSQL_URL=mysql://root:t@127.0.0.1:33306/t cargo test --test ownership
//! and passes without doing anything otherwise (CI has no MySQL).

use serde_json::json;
use sqlx::Row;
use writer_runner::db::{self, Lost, Pool};

/// The columns these writes touch, with description_drafts' types.
async fn setup() -> Option<Pool> {
    let url = std::env::var("WR_TEST_MYSQL_URL").ok()?;
    let pool = sqlx::mysql::MySqlPoolOptions::new().connect(&url).await.expect("connect");
    // IF NOT EXISTS and an id per test: the tests run in parallel.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS description_drafts (
            id BIGINT UNSIGNED PRIMARY KEY, status VARCHAR(20) NOT NULL, stage_running TINYINT UNSIGNED NULL,
            step TINYINT UNSIGNED NOT NULL DEFAULT 0, text_step1 TEXT NULL, attention_reason VARCHAR(40) NULL,
            error TEXT NULL, prompt_versions JSON NULL, models JSON NULL, finished_at TIMESTAMP NULL, updated_at TIMESTAMP NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();
    Some(pool)
}

async fn insert(pool: &Pool, id: i64, status: &str, stage: Option<i64>) {
    sqlx::query("DELETE FROM description_drafts WHERE id = ?").bind(id).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO description_drafts (id, status, stage_running, step, prompt_versions) VALUES (?, ?, ?, 0, '{\"research\": 11}')")
        .bind(id)
        .bind(status)
        .bind(stage)
        .execute(pool)
        .await
        .unwrap();
}

async fn row(pool: &Pool, id: i64) -> (String, Option<i64>, Option<String>, Option<String>) {
    let r = sqlx::query("SELECT status, CAST(stage_running AS SIGNED) s, text_step1, CAST(prompt_versions AS CHAR) pv FROM description_drafts WHERE id = ?")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap();
    (r.get("status"), r.get("s"), r.get("text_step1"), r.get("pv"))
}

fn is_lost(r: anyhow::Result<()>) -> bool {
    r.err().is_some_and(|e| e.downcast_ref::<Lost>().is_some())
}

#[tokio::test]
async fn writes_land_while_the_stage_owns_the_draft() {
    let Some(pool) = setup().await else { return };
    insert(&pool, 1, "running", Some(1)).await;

    db::update_draft(&pool, 1, 1, &[("text_step1", json!("v1")), ("step", json!(1))]).await.unwrap();
    // The same values again within the same second: MySQL changes no row, which
    // must not read as lost.
    db::update_draft(&pool, 1, 1, &[("text_step1", json!("v1")), ("step", json!(1))]).await.unwrap();
    db::stamp_prompts(&pool, 1, 1, &[("main", 40, "gpt-6.2-sol")]).await.unwrap();
    // advance(): the next stage's claim, then that stage owns it.
    db::update_draft(&pool, 1, 1, &[("stage_running", json!(2)), ("step", json!(2))]).await.unwrap();

    let (status, stage, text, pv) = row(&pool, 1).await;
    assert_eq!((status.as_str(), stage, text.as_deref()), ("running", Some(2), Some("v1")));
    let pv: serde_json::Value = serde_json::from_str(&pv.unwrap()).unwrap();
    assert_eq!((pv["research"].as_i64(), pv["main"].as_i64()), (Some(11), Some(40)), "merged, not replaced");
    assert!(is_lost(db::update_draft(&pool, 1, 1, &[("text_step1", json!("late"))]).await), "stage 1 no longer owns it");
}

#[tokio::test]
async fn a_reset_draft_is_left_as_the_reset_put_it() {
    let Some(pool) = setup().await else { return };
    // Pipeline::resetStuck while stage 1 was under way: Waiting, nothing running.
    insert(&pool, 2, "waiting", None).await;

    assert!(is_lost(db::update_draft(&pool, 2, 1, &[("text_step1", json!("late")), ("step", json!(1))]).await));
    assert!(is_lost(db::update_draft(&pool, 2, 1, &[("stage_running", json!(2)), ("step", json!(2))]).await), "no next-stage claim");
    assert!(is_lost(db::update_draft(&pool, 2, 1, &[("status", json!("attention")), ("stage_running", serde_json::Value::Null)]).await));
    assert!(is_lost(db::stamp_prompts(&pool, 2, 1, &[("main", 40, "gpt-6.2-sol")]).await));

    let (status, stage, text, pv) = row(&pool, 2).await;
    assert_eq!((status.as_str(), stage, text), ("waiting", None, None));
    assert!(!pv.unwrap().contains("main"), "no stamp put back");

    // Rerun on another stage meanwhile: Running, but not on stage 1.
    insert(&pool, 3, "running", Some(0)).await;
    assert!(is_lost(db::update_draft(&pool, 3, 1, &[("text_step1", json!("late"))]).await));
    assert_eq!(row(&pool, 3).await.2, None);
}
