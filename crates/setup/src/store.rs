//! What setting up asks of Postgres, as the database's owner: the statements, and the reading of
//! their rows.

use sqlx::PgPool;
use uuid::Uuid;
use yn_core::config::Limits;
use yn_core::error::{Error, Result};

/// The shared model as it is to be saved.
pub struct SharedModel<'a> {
    pub id: Uuid,
    pub name: &'a str,
    pub base_url: &'a str,
    pub model: &'a str,
    pub context_tokens: i32,
    pub reasoning: bool,
    pub key_cipher: Option<Vec<u8>>,
    pub key_version: Option<i32>,
}

/// The shared model as it is saved now.
pub struct Saved {
    pub id: Uuid,
    pub base_url: String,
    pub model: String,
}

pub trait SetupStore: Send + Sync {
    fn run_migrations(&self) -> impl Future<Output = Result<()>> + Send;

    fn set_password(&self, role: &str, password: &str) -> impl Future<Output = Result<()>> + Send;

    /// Writes the limits the database itself enforces. `quota_bytes` is each account's storage.
    fn apply_limits(&self, limits: &Limits, quota_bytes: i64) -> impl Future<Output = Result<()>> + Send;

    /// The accounts, not deleted, with this email in any case.
    fn accounts_with(&self, email: &str) -> impl Future<Output = Result<Vec<Uuid>>> + Send;

    /// Lets an account, or with none the shared model, use a private address. Once is enough.
    fn insert_grant(&self, account: Option<Uuid>, host: &str, port: i32) -> impl Future<Output = Result<()>> + Send;

    fn shared_model(&self) -> impl Future<Output = Result<Option<Saved>>> + Send;

    fn save_shared_model(&self, model: SharedModel<'_>) -> impl Future<Output = Result<()>> + Send;

    /// In one transaction, puts every job with a passage embedded by another model than `model`
    /// back in the queue. Returns how many.
    fn requeue_stale(&self, model: &str) -> impl Future<Output = Result<usize>> + Send;
}

const APPLY_LIMITS: &str = "UPDATE settings SET default_quota_bytes = $1, max_file_bytes = $2, uploads_per_user = $3,
    jobs_per_user = $4, lease_seconds = $5, max_job_failures = $6, admin_recent_seconds = $7,
    backoff_base_seconds = $8, backoff_max_seconds = $9, claim_candidates = $10,
    upload_abandon_seconds = $11, deletion_days = $12, usage_keep_days = $13,
    note_version_keep_days = $14, heading_chars = $15";

fn limits_query(
    limits: &Limits,
    quota_bytes: i64,
) -> sqlx::query::Query<'_, sqlx::Postgres, sqlx::postgres::PgArguments> {
    sqlx::query(APPLY_LIMITS)
        .bind(quota_bytes)
        .bind(limits.max_file_bytes() as i64)
        .bind(limits.uploads_per_user)
        .bind(limits.jobs_per_user)
        .bind(limits.job_lease_seconds)
        .bind(limits.job_max_failures)
        .bind(limits.admin_recent_seconds)
        .bind(limits.backoff_base_seconds)
        .bind(limits.backoff_max_seconds)
        .bind(limits.claim_candidates)
        .bind(limits.upload_abandon_seconds)
        .bind(limits.deletion_days)
        .bind(limits.usage_keep_days)
        .bind(limits.note_version_keep_days)
        .bind(limits.max_heading_chars as i32)
}

const SAVE_SHARED: &str = "INSERT INTO endpoint
    (id, name, base_url, model, context_tokens, vision, reasoning, key_cipher, key_version)
    VALUES ($1, $2, $3, $4, $5, false, $6, $7, $8)
    ON CONFLICT (id) DO UPDATE SET name = $2, base_url = $3, model = $4, context_tokens = $5, vision = false,
      reasoning = $6, key_cipher = $7, key_version = $8, revision = endpoint.revision + 1";

/// Jobs with a passage embedded by another model than `$1`, of files that can still be searched and
/// of the current version of each note. Locked, so a worker writing under one finishes first.
const STALE_JOBS: &str = "SELECT j.id FROM job j
    WHERE (j.state <> 'failed' OR j.source_id IN (SELECT id FROM source WHERE status = 'ready'))
    AND (j.note_version_id IS NULL
         OR j.note_version_id IN (SELECT current_version FROM note))
    AND EXISTS (SELECT 1 FROM chunk c WHERE c.embedding_model <> $1
                AND coalesce(c.source_id, c.note_version_id) = coalesce(j.source_id, j.note_version_id))
    ORDER BY j.id FOR UPDATE OF j";
const CLEAR_VECTORS: &str = "UPDATE chunk c SET embedding = NULL, embedding_model = NULL FROM job j
    WHERE j.id = ANY($1) AND c.embedding_model <> $2
      AND coalesce(c.source_id, c.note_version_id) = coalesce(j.source_id, j.note_version_id)";
const FILES_PROCESSING: &str = "UPDATE source SET status = 'processing'
    WHERE id IN (SELECT source_id FROM job WHERE id = ANY($1))";
const NOTES_PROCESSING: &str = "UPDATE note_version SET ready = false
    WHERE id IN (SELECT note_version_id FROM job WHERE id = ANY($1))";
/// Parsing stays done, so the worker only embeds. A worker holding the job loses its lease.
const REQUEUE: &str = "UPDATE job j SET state = 'queued', parsed = true, lease_hash = NULL, lease_until = NULL,
    failures = 0, waits = 0, run_after = now(), error = NULL,
    chunks_embedded = (SELECT count(*) FROM chunk c WHERE c.embedding IS NOT NULL
        AND coalesce(c.source_id, c.note_version_id) = coalesce(j.source_id, j.note_version_id))
    WHERE j.id = ANY($1)";

async fn requeue(tx: &mut yn_core::db::Tx, jobs: &[Uuid], model: &str) -> Result<()> {
    sqlx::query(CLEAR_VECTORS).bind(jobs).bind(model).execute(&mut **tx).await?;
    for sql in [FILES_PROCESSING, NOTES_PROCESSING, REQUEUE] {
        sqlx::query(sql).bind(jobs).execute(&mut **tx).await?;
    }
    Ok(())
}

impl SetupStore for PgPool {
    async fn run_migrations(&self) -> Result<()> {
        sqlx::migrate!("../../migrations").run(self).await.map_err(|e| Error::internal(format!("migration: {e}")))
    }

    /// ALTER ROLE takes no parameters, so the statement is made by format(), which quotes both.
    async fn set_password(&self, role: &str, password: &str) -> Result<()> {
        let make = "SELECT format('ALTER ROLE %I PASSWORD %L', $1::text, $2::text)";
        let (sql,): (String,) = sqlx::query_as(make).bind(role).bind(password).fetch_one(self).await?;
        sqlx::query(sqlx::AssertSqlSafe(sql)).execute(self).await?;
        Ok(())
    }

    async fn apply_limits(&self, limits: &Limits, quota_bytes: i64) -> Result<()> {
        limits_query(limits, quota_bytes).execute(self).await?;
        Ok(())
    }

    async fn accounts_with(&self, email: &str) -> Result<Vec<Uuid>> {
        // Deleted accounts linger for a while and may share the address of a newer one.
        let find = "SELECT id FROM account WHERE lower(email) = lower($1) AND deleted_at IS NULL";
        let found: Vec<(Uuid,)> = sqlx::query_as(find).bind(email).fetch_all(self).await?;
        Ok(found.into_iter().map(|(id,)| id).collect())
    }

    async fn insert_grant(&self, account: Option<Uuid>, host: &str, port: i32) -> Result<()> {
        let insert = "INSERT INTO private_grant (account_id, host, port) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING";
        sqlx::query(insert).bind(account).bind(host).bind(port).execute(self).await?;
        Ok(())
    }

    async fn shared_model(&self) -> Result<Option<Saved>> {
        let find = "SELECT id, base_url, model FROM endpoint WHERE account_id IS NULL";
        let old: Option<(Uuid, String, String)> = sqlx::query_as(find).fetch_optional(self).await?;
        Ok(old.map(|(id, base_url, model)| Saved { id, base_url, model }))
    }

    async fn save_shared_model(&self, model: SharedModel<'_>) -> Result<()> {
        let query = sqlx::query(SAVE_SHARED).bind(model.id).bind(model.name).bind(model.base_url).bind(model.model);
        let query = query.bind(model.context_tokens).bind(model.reasoning);
        query.bind(model.key_cipher).bind(model.key_version).execute(self).await?;
        Ok(())
    }

    async fn requeue_stale(&self, model: &str) -> Result<usize> {
        let mut tx = self.begin().await?;
        let found: Vec<(Uuid,)> = sqlx::query_as(STALE_JOBS).bind(model).fetch_all(&mut *tx).await?;
        let jobs: Vec<Uuid> = found.into_iter().map(|(id,)| id).collect();
        requeue(&mut tx, &jobs, model).await?;
        tx.commit().await?;
        Ok(jobs.len())
    }
}
