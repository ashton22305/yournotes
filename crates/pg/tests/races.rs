//! The lock order (migrations/0001) holds: racing a worker's writes, a saved exchange, an upload,
//! a source delete and a notebook delete in one notebook never deadlocks (40P01). Each may fail
//! for its own reason (lease lost, not found, cited file gone); none may fail by deadlock.

mod common;

use common::*;
use sqlx::{AssertSqlSafe, PgPool};
use std::time::Duration;
use uuid::Uuid;
use yn_contracts::secret::{LeaseToken, SessionToken};
use yn_pg::testing::{Role, TestDb, raw_tx};

type Step = Result<(), String>;

async fn worker_writes(pool: PgPool, lease: LeaseToken, ids: (Uuid, Uuid, Uuid)) -> Step {
    let (user, notebook, source) = ids;
    let mut tx = raw_tx(&pool, "", lease.expose()).await;
    sqlx::query("SELECT ingest_start()")
        .execute(&mut *tx)
        .await
        .map_err(code)?;
    for seq in 0..20 {
        sqlx::query("INSERT INTO chunk (user_id, notebook_id, source_id, seq, locator, body) VALUES ($1, $2, $3, $4, '{}', 'text')")
            .bind(user)
            .bind(notebook)
            .bind(source)
            .bind(seq)
            .execute(&mut *tx)
            .await
            .map_err(code)?;
        tokio::task::yield_now().await;
    }
    sqlx::query(AssertSqlSafe(format!(
        "UPDATE chunk SET embedding = {VECTOR}, embedding_model = 'm'"
    )))
    .execute(&mut *tx)
    .await
    .map_err(code)?;
    sqlx::query("SELECT ingest_publish()")
        .execute(&mut *tx)
        .await
        .map_err(code)?;
    tx.commit().await.map_err(code)
}

async fn save_exchange(pool: PgPool, session: SessionToken, ids: (Uuid, Uuid, Uuid, Uuid)) -> Step {
    let (user, notebook, conversation, chunk) = ids;
    let mut tx = raw_tx(&pool, session.expose(), "").await;
    let seq: i32 = sqlx::query_scalar("SELECT next_exchange($1)")
        .bind(conversation)
        .fetch_one(&mut *tx)
        .await
        .map_err(code)?;
    let answer: Uuid = sqlx::query_scalar(
        "INSERT INTO message (user_id, notebook_id, conversation_id, seq, role, outcome, body)
         VALUES ($1, $2, $3, $4, 'assistant', 'answered', '{}') RETURNING id",
    )
    .bind(user)
    .bind(notebook)
    .bind(conversation)
    .bind(seq + 1)
    .fetch_one(&mut *tx)
    .await
    .map_err(code)?;
    tokio::time::sleep(Duration::from_millis(5)).await;
    sqlx::query("INSERT INTO citation (user_id, notebook_id, message_id, seq, part, chunk_id, quote) VALUES ($1, $2, $3, 0, 'c1', $4, 'Mitochondria')")
        .bind(user)
        .bind(notebook)
        .bind(answer)
        .bind(chunk)
        .execute(&mut *tx)
        .await
        .map_err(code)?;
    tx.commit().await.map_err(code)
}

async fn upload(pool: PgPool, session: SessionToken, ids: (Uuid, Uuid), n: u8) -> Step {
    let (user, notebook) = ids;
    let call = |sql: &'static str| sqlx::query_scalar::<_, Uuid>(sql);
    let mut tx = raw_tx(&pool, session.expose(), "").await;
    let source = call("SELECT start_upload($1, 'x', 'text/plain')")
        .bind(notebook)
        .fetch_one(&mut *tx)
        .await
        .map_err(code)?;
    tx.commit().await.map_err(code)?;
    let mut tx = raw_tx(&pool, session.expose(), "").await;
    sqlx::query("INSERT INTO source_blob VALUES ($1, $2, $3, 0, 'data')")
        .bind(user)
        .bind(notebook)
        .bind(source)
        .execute(&mut *tx)
        .await
        .map_err(code)?;
    tx.commit().await.map_err(code)?;
    let mut tx = raw_tx(&pool, session.expose(), "").await;
    call("SELECT finish_upload($1, $2)")
        .bind(source)
        .bind(vec![n; 32])
        .fetch_one(&mut *tx)
        .await
        .map_err(code)?;
    tx.commit().await.map_err(code)
}

async fn call(pool: PgPool, session: SessionToken, sql: &'static str, id: Uuid, after: Duration) -> Step {
    tokio::time::sleep(after).await;
    let mut tx = raw_tx(&pool, session.expose(), "").await;
    sqlx::query(sql).bind(id).execute(&mut *tx).await.map_err(code)?;
    tx.commit().await.map_err(code)
}

#[tokio::test]
async fn racing_writers_never_deadlock() {
    let db = TestDb::new().await;
    let api = db.pool_of(Role::Api, 12).await;
    let worker = db.pool_of(Role::Worker, 4).await;
    let mut outcomes: Vec<Step> = vec![];

    for round in 0..12u64 {
        let a = db.user().await;
        let n = db.notebook(&a).await;
        let leased = db.source(&a, n, "queued").await;
        db.ingest_job(&a, n, leased, None).await;
        let lease = db.claim().await;
        let ready = db.source(&a, n, "ready").await;
        let chunk = db.chunk(&a, n, ready, 0, "Mitochondria make ATP.").await;
        let conversation = db.conversation(&a, n, None).await;
        let (u, s) = (a.id.0, a.session.clone());
        let stagger = Duration::from_millis(round * 3 % 25);

        let tasks = vec![
            tokio::spawn(worker_writes(worker.clone(), lease, (u, n.0, leased.0))),
            tokio::spawn(save_exchange(api.clone(), s.clone(), (u, n.0, conversation.0, chunk.0))),
            tokio::spawn(save_exchange(api.clone(), s.clone(), (u, n.0, conversation.0, chunk.0))),
            tokio::spawn(upload(api.clone(), s.clone(), (u, n.0), round as u8)),
            tokio::spawn(call(
                api.clone(),
                s.clone(),
                "SELECT delete_source($1)",
                ready.0,
                stagger,
            )),
            tokio::spawn(call(
                api.clone(),
                s.clone(),
                "SELECT cancel_job(id) FROM job WHERE source_id = $1",
                leased.0,
                stagger / 2,
            )),
            tokio::spawn(call(
                api.clone(),
                s.clone(),
                "SELECT delete_notebook($1)",
                n.0,
                stagger * 2,
            )),
        ];
        for task in tasks {
            outcomes.push(task.await.unwrap());
        }
    }
    let deadlocks = outcomes
        .iter()
        .filter(|o| o.as_ref().err().map(String::as_str) == Some("40P01"))
        .count();
    let unexpected: Vec<_> = outcomes
        .iter()
        .filter_map(|o| o.as_ref().err())
        .filter(|c| !["YN001", "YN005", "YN007", "YN009", "23503", "42501"].contains(&c.as_str()))
        .collect();
    assert_eq!(deadlocks, 0, "{outcomes:?}");
    assert!(unexpected.is_empty(), "{unexpected:?}");
    assert!(
        outcomes.iter().filter(|o| o.is_ok()).count() > outcomes.len() / 3,
        "{outcomes:?}"
    );
}
