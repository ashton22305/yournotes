//! Saved exchanges: ordered, immutable, and every citation re-checked by the database.

mod common;

use common::*;
use sqlx::PgPool;
use uuid::Uuid;
use yn_contracts::Error;
use yn_contracts::ids::{ChunkId, ConversationId};
use yn_pg::testing::{Role, TestDb, TestUser};

const BODY: &str = "Mitochondria make most of the cell's ATP.";

/// The save_exchange shape: reserve numbers, question, answer, one citation.
async fn save(
    api: &PgPool,
    user: &TestUser,
    world: &World,
    conversation: ConversationId,
    chunk: ChunkId,
    quote: &str,
) -> Result<i32, Error> {
    let mut tx = yn_pg::begin_session(api, &user.session).await?;
    let seq: i32 = sqlx::query_scalar("SELECT next_exchange($1)")
        .bind(conversation.0)
        .fetch_one(&mut *tx)
        .await
        .map_err(yn_pg::db_error)?;
    sqlx::query(
        "INSERT INTO message (user_id, notebook_id, conversation_id, seq, role, body)
         VALUES ($1, $2, $3, $4, 'user', '{}')",
    )
    .bind(user.id.0)
    .bind(world.notebook.0)
    .bind(conversation.0)
    .bind(seq)
    .execute(&mut *tx)
    .await
    .map_err(yn_pg::db_error)?;
    let answer: Uuid = sqlx::query_scalar(
        "INSERT INTO message (user_id, notebook_id, conversation_id, seq, role, outcome, body)
         VALUES ($1, $2, $3, $4, 'assistant', 'answered', '{}') RETURNING id",
    )
    .bind(user.id.0)
    .bind(world.notebook.0)
    .bind(conversation.0)
    .bind(seq + 1)
    .fetch_one(&mut *tx)
    .await
    .map_err(yn_pg::db_error)?;
    sqlx::query(
        "INSERT INTO citation (user_id, notebook_id, message_id, seq, part, chunk_id, quote)
         VALUES ($1, $2, $3, 0, 'c1', $4, $5)",
    )
    .bind(user.id.0)
    .bind(world.notebook.0)
    .bind(answer)
    .bind(chunk.0)
    .bind(quote)
    .execute(&mut *tx)
    .await
    .map_err(yn_pg::db_error)?;
    tx.commit().await.map_err(yn_pg::db_error)?;
    Ok(seq)
}

#[tokio::test]
async fn exchanges_are_numbered_and_citations_come_from_the_database() {
    let db = TestDb::new().await;
    let a = db.user().await;
    let w = World::new(&db, &a).await;
    let api = db.pool(Role::Api).await;
    let conv = db.conversation(&a, w.notebook, Some(&[w.source])).await;
    assert_eq!(save(&api, &a, &w, conv, w.chunk, "most of the cell's ATP").await, Ok(0));
    assert_eq!(save(&api, &a, &w, conv, w.chunk, "Mitochondria make").await, Ok(2));
    let saved: Vec<(i32, String, serde_json::Value)> = sqlx::query_as(
        "SELECT m.seq, c.source_title, c.locator FROM citation c JOIN message m ON m.id = c.message_id
         WHERE m.conversation_id = $1 ORDER BY m.seq",
    )
    .bind(conv.0)
    .fetch_all(&db.admin)
    .await
    .unwrap();
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[0].1, "Lecture 4");
    assert_eq!(saved[0].2, serde_json::json!({"page": 1}));

    // A question is even, its answer odd.
    let s = a.session.expose();
    let bad = format!(
        "INSERT INTO message (user_id, notebook_id, conversation_id, seq, role, body) VALUES ({}, {}, {}, 9, 'user', '{{}}')",
        q(a.id.0),
        q(w.notebook.0),
        q(conv.0)
    );
    assert_eq!(run(&api, s, "", &bad).await, Err("23514".into()));
}

#[tokio::test]
async fn citations_are_rechecked() {
    let db = TestDb::new().await;
    let a = db.user().await;
    let w = World::new(&db, &a).await;
    let api = db.pool(Role::Api).await;
    let unselected = db.source(&a, w.notebook, "ready").await;
    let other_chunk = db.chunk(&a, w.notebook, unselected, 0, BODY).await;
    let processing = db.source(&a, w.notebook, "processing").await;
    let unready_chunk = db.chunk(&a, w.notebook, processing, 0, BODY).await;
    let elsewhere = db.notebook(&a).await;
    let far = db.source(&a, elsewhere, "ready").await;
    let far_chunk = db.chunk(&a, elsewhere, far, 0, BODY).await;
    let conv = db.conversation(&a, w.notebook, Some(&[w.source, processing])).await;
    let gone = Error::Conflict(yn_pg::CITED_FILE_GONE.into());

    assert_eq!(
        save(&api, &a, &w, conv, other_chunk, "Mitochondria").await,
        Err(gone.clone()),
        "not selected"
    );
    assert_eq!(
        save(&api, &a, &w, conv, unready_chunk, "Mitochondria").await,
        Err(gone.clone()),
        "not ready"
    );
    assert_eq!(
        save(&api, &a, &w, conv, far_chunk, "Mitochondria").await,
        Err(gone.clone()),
        "other notebook"
    );
    for quote in ["Mitochondria make all", "a.", ""] {
        assert!(
            matches!(save(&api, &a, &w, conv, w.chunk, quote).await, Err(Error::Internal(_))),
            "{quote:?}"
        );
    }
    // A conversation over every ready source accepts the unselected one.
    let all = db.conversation(&a, w.notebook, None).await;
    assert_eq!(save(&api, &a, &w, all, other_chunk, "Mitochondria").await, Ok(0));
}

#[tokio::test]
async fn deleting_a_source_keeps_saved_answers_readable() {
    let db = TestDb::new().await;
    let a = db.user().await;
    let w = World::new(&db, &a).await;
    let api = db.pool(Role::Api).await;
    let mut tx = yn_pg::begin_session(&api, &a.session).await.unwrap();
    sqlx::query("SELECT delete_source($1)")
        .bind(w.source.0)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let (chunk, source, title): (Option<Uuid>, Option<Uuid>, String) =
        sqlx::query_as("SELECT chunk_id, source_id, source_title FROM citation WHERE id = $1")
            .bind(w.citation)
            .fetch_one(&db.admin)
            .await
            .unwrap();
    assert_eq!((chunk, source, title.as_str()), (None, None, "Lecture 4"));
}

#[tokio::test]
async fn cancel_is_for_unfinished_jobs_of_your_own() {
    let db = TestDb::new().await;
    let (a, b) = (db.user().await, db.user().await);
    let w = World::new(&db, &a).await;
    let api = db.pool(Role::Api).await;
    let sql = format!("SELECT cancel_job({})", q(w.job.0));
    assert_eq!(run(&api, b.session.expose(), "", &sql).await, Err("YN007".into()));
    assert_eq!(db.job_state(w.job).await.0, "queued");

    let mut tx = yn_pg::begin_session(&api, &a.session).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(sql.clone()))
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(db.job_state(w.job).await.0, "cancelled");
    assert_eq!(
        db.status(w.job_source).await,
        ("failed".into(), Some("Cancelled.".into()))
    );
    assert_eq!(run(&api, a.session.expose(), "", &sql).await, Err("YN009".into()));
}

#[tokio::test]
async fn deleting_a_notebook_removes_everything_in_it() {
    let db = TestDb::new().await;
    let a = db.user().await;
    let w = World::new(&db, &a).await;
    db.claim().await;
    let api = db.pool(Role::Api).await;
    let mut tx = yn_pg::begin_session(&api, &a.session).await.unwrap();
    sqlx::query("SELECT delete_notebook($1)")
        .bind(w.notebook.0)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    for table in [
        "source",
        "source_blob",
        "segment",
        "chunk",
        "conversation",
        "message",
        "citation",
        "study_item",
        "attempt",
        "job",
    ] {
        let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(n, 0, "{table}");
    }
}
