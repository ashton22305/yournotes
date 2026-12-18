//! Probing helpers shared by the database tests. Ids are formatted into SQL: they are uuids.
#![allow(dead_code)]

use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;
use yn_contracts::ids::*;
use yn_pg::testing::{TestDb, TestUser, raw_tx};

/// Runs `sql` in its own transaction with these settings, then rolls back.
/// Ok(rows affected) or Err(SQLSTATE).
pub async fn run(pool: &PgPool, session: &str, lease: &str, sql: &str) -> Result<u64, String> {
    let mut tx = raw_tx(pool, session, lease).await;
    let result = sqlx::raw_sql(AssertSqlSafe(sql.to_owned())).execute(&mut *tx).await;
    tx.rollback().await.ok();
    result.map(|done| done.rows_affected()).map_err(code)
}

/// The first column of each row, as text, or Err(SQLSTATE).
pub async fn rows(pool: &PgPool, session: &str, lease: &str, sql: &str) -> Result<Vec<String>, String> {
    let mut tx = raw_tx(pool, session, lease).await;
    let result = sqlx::query_scalar::<_, Option<String>>(AssertSqlSafe(format!("SELECT q::text FROM ({sql}) AS t(q)")))
        .fetch_all(&mut *tx)
        .await;
    tx.rollback().await.ok();
    result
        .map(|v| v.into_iter().map(|s| s.unwrap_or_default()).collect())
        .map_err(code)
}

pub fn code(error: sqlx::Error) -> String {
    match error {
        sqlx::Error::Database(db) => {
            let code = db.code().map(|c| c.into_owned()).unwrap_or_default();
            if code == "40P01" {
                let pg = db.downcast_ref::<sqlx::postgres::PgDatabaseError>();
                eprintln!("DEADLOCK: {:?}\nWHERE: {:?}", pg.detail(), pg.r#where());
            }
            code
        }
        other => format!("client error: {other}"),
    }
}

pub fn q(id: Uuid) -> String {
    format!("'{id}'::uuid")
}

/// One user's content of every kind, with ids for probing.
pub struct World {
    pub notebook: NotebookId,
    pub source: SourceId,
    pub chunk: ChunkId,
    pub conversation: ConversationId,
    pub message: Uuid,
    pub citation: Uuid,
    pub study_item: Uuid,
    pub endpoint: EndpointId,
    pub job: JobId,
    pub job_source: SourceId,
}

impl World {
    pub async fn new(db: &TestDb, user: &TestUser) -> Self {
        let notebook = db.notebook(user).await;
        let source = db.source(user, notebook, "ready").await;
        let chunk = db
            .chunk(user, notebook, source, 0, "Mitochondria make most of the cell's ATP.")
            .await;
        let conversation = db.conversation(user, notebook, None).await;
        let endpoint = db.endpoint(user).await;
        let job_source = db.source(user, notebook, "queued").await;
        let job = db.ingest_job(user, notebook, job_source, Some(endpoint)).await;
        let u = user.id.0;
        let message: Uuid = sqlx::query_scalar(
            "INSERT INTO message (user_id, notebook_id, conversation_id, seq, role, outcome, body)
             VALUES ($1, $2, $3, 1, 'assistant', 'answered', '{}') RETURNING id",
        )
        .bind(u)
        .bind(notebook.0)
        .bind(conversation.0)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        let citation: Uuid = sqlx::query_scalar(
            "INSERT INTO citation (user_id, notebook_id, message_id, seq, part, chunk_id, source_id,
                                   source_title, locator, quote)
             VALUES ($1, $2, $3, 0, 'c1', $4, $5, 'Lecture 4', '{\"page\":1}', 'most of the cell''s ATP')
             RETURNING id",
        )
        .bind(u)
        .bind(notebook.0)
        .bind(message)
        .bind(chunk.0)
        .bind(source.0)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        let study_item: Uuid = sqlx::query_scalar(
            "INSERT INTO study_item (user_id, notebook_id, kind, source_ids, body)
             VALUES ($1, $2, 'quiz', ARRAY[$3::uuid], '{}') RETURNING id",
        )
        .bind(u)
        .bind(notebook.0)
        .bind(source.0)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        sqlx::query("INSERT INTO attempt (user_id, notebook_id, study_item_id, responses) VALUES ($1, $2, $3, '[]')")
            .bind(u)
            .bind(notebook.0)
            .bind(study_item)
            .execute(&db.admin)
            .await
            .unwrap();
        sqlx::query("INSERT INTO segment VALUES ($1, $2, $3, 0, '{\"page\":1}', 'text', 'test', 'Mitochondria')")
            .bind(u)
            .bind(notebook.0)
            .bind(source.0)
            .execute(&db.admin)
            .await
            .unwrap();
        sqlx::query("INSERT INTO private_endpoint_grant VALUES ($1, 'host.docker.internal', 11434)")
            .bind(u)
            .execute(&db.admin)
            .await
            .unwrap();
        Self {
            notebook,
            source,
            chunk,
            conversation,
            message,
            citation,
            study_item,
            endpoint,
            job,
            job_source,
        }
    }
}

/// A 768-dimension vector literal for chunk embeddings.
pub const VECTOR: &str = "array_fill(0.1::real, ARRAY[768])::vector";
