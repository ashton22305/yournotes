//! Migrations, role passwords, limits, private-address grants and re-embedding: the things run by hand.

use crate::config::Limits;
use crate::error::{Error, Result};
use sqlx::PgPool;
use uuid::Uuid;

pub const ROLES: [&str; 5] = ["auth", "admin", "api", "worker", "gateway"];

/// ALTER ROLE takes no parameters, so the statement is made by format(), which quotes both.
async fn set_password(db: &PgPool, role: &str, password: &str) -> Result<()> {
    let make = "SELECT format('ALTER ROLE %I PASSWORD %L', $1::text, $2::text)";
    let (sql,): (String,) = sqlx::query_as(make).bind(role).bind(password).fetch_one(db).await?;
    sqlx::query(sqlx::AssertSqlSafe(sql)).execute(db).await?;
    Ok(())
}

const APPLY_LIMITS: &str = "UPDATE settings SET default_quota_bytes = $1, max_file_bytes = $2, uploads_per_user = $3,
    jobs_per_user = $4, lease_seconds = $5, max_job_failures = $6, admin_recent_seconds = $7,
    backoff_base_seconds = $8, backoff_max_seconds = $9, claim_candidates = $10,
    upload_abandon_seconds = $11, deletion_days = $12, usage_keep_days = $13,
    note_version_keep_days = $14";

async fn apply_limits(db: &PgPool, limits: &Limits) -> Result<()> {
    sqlx::query(APPLY_LIMITS)
        .bind((limits.storage_per_user_gb * 1024 * 1024 * 1024) as i64)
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
        .execute(db)
        .await?;
    Ok(())
}

pub async fn migrate(db: &PgPool, limits: &Limits, passwords: &[(&str, String)]) -> Result<()> {
    sqlx::migrate!("./migrations").run(db).await.map_err(|e| Error::internal(format!("migration: {e}")))?;
    for (role, password) in passwords {
        set_password(db, role, password).await?;
    }
    apply_limits(db, limits).await
}

/// The one live account with this email.
async fn account_with(db: &PgPool, email: &str) -> Result<Uuid> {
    // Deleted accounts linger for a while and may share the address of a newer one.
    let find = "SELECT id FROM account WHERE lower(email) = lower($1) AND deleted_at IS NULL";
    let found: Vec<(Uuid,)> = sqlx::query_as(find).bind(email).fetch_all(db).await?;
    match found[..] {
        [(id,)] => Ok(id),
        [] => Err(Error::invalid("No account has that email.")),
        _ => Err(Error::invalid("More than one account has that email.")),
    }
}

/// Lets one account, or the shared model (`who = "shared"`), use a private address.
pub async fn grant(db: &PgPool, who: &str, host: &str, port: u16) -> Result<()> {
    let account = if who == "shared" { None } else { Some(account_with(db, who).await?) };
    let insert = "INSERT INTO private_grant (account_id, host, port) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING";
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    sqlx::query(insert).bind(account).bind(host).bind(i32::from(port)).execute(db).await?;
    Ok(())
}

/// Jobs with a passage embedded by another model than `$1`, of files that can still be searched and
/// of the current version of each note. Locked, so a worker writing under one finishes first.
const STALE_JOBS: &str = "SELECT j.id FROM job j WHERE j.state <> 'failed'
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

async fn requeue(tx: &mut crate::db::Tx, jobs: &[Uuid], model: &str) -> Result<()> {
    sqlx::query(CLEAR_VECTORS).bind(jobs).bind(model).execute(&mut **tx).await?;
    for sql in [FILES_PROCESSING, NOTES_PROCESSING, REQUEUE] {
        sqlx::query(sql).bind(jobs).execute(&mut **tx).await?;
    }
    Ok(())
}

/// Puts everything embedded by another model than `model` back in the queue, to be embedded again.
/// Run as the owner: the worker may only write vectors under a lease. No queue message is needed:
/// the worker looks for jobs when idle, and maintenance wakes it. Returns how many jobs.
pub async fn reembed(db: &PgPool, model: &str) -> Result<usize> {
    let mut tx = db.begin().await?;
    let found: Vec<(Uuid,)> = sqlx::query_as(STALE_JOBS).bind(model).fetch_all(&mut *tx).await?;
    let jobs: Vec<Uuid> = found.into_iter().map(|(id,)| id).collect();
    requeue(&mut tx, &jobs, model).await?;
    tx.commit().await?;
    crate::log::info("reembed_queued", serde_json::json!({"jobs": jobs.len()}));
    Ok(jobs.len())
}
