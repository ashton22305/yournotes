//! Migrations, role passwords, limits and private-address grants: the things run by hand.

use crate::config::Limits;
use crate::error::{Error, Result};
use sqlx::PgPool;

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
async fn account_with(db: &PgPool, email: &str) -> Result<uuid::Uuid> {
    // Deleted accounts linger for a while and may share the address of a newer one.
    let find = "SELECT id FROM account WHERE lower(email) = lower($1) AND deleted_at IS NULL";
    let found: Vec<(uuid::Uuid,)> = sqlx::query_as(find).bind(email).fetch_all(db).await?;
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
