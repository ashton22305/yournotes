//! Migrations, role passwords, limits, private-address grants, re-embedding, and the shared model a
//! development install starts with.

use sqlx::PgPool;
use uuid::Uuid;
use yn_core::config::Limits;
use yn_core::error::{Error, Result};
use yn_core::vault::{Vault, model_key_binding};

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
    note_version_keep_days = $14, heading_chars = $15";

fn limits_query(limits: &Limits) -> sqlx::query::Query<'_, sqlx::Postgres, sqlx::postgres::PgArguments> {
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
        .bind(limits.max_heading_chars as i32)
}

async fn apply_limits(db: &PgPool, limits: &Limits) -> Result<()> {
    limits_query(limits).execute(db).await?;
    Ok(())
}

pub async fn migrate(db: &PgPool, limits: &Limits, passwords: &[(&str, String)]) -> Result<()> {
    sqlx::migrate!("../../migrations").run(db).await.map_err(|e| Error::internal(format!("migration: {e}")))?;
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

/// Puts everything embedded by another model than `model` back in the queue, to be embedded again.
/// Run as the owner: the worker may only write vectors under a lease. No queue message is needed:
/// the worker looks for jobs when idle, and maintenance wakes it. Returns how many jobs.
pub async fn reembed(db: &PgPool, model: &str) -> Result<usize> {
    let mut tx = db.begin().await?;
    let found: Vec<(Uuid,)> = sqlx::query_as(STALE_JOBS).bind(model).fetch_all(&mut *tx).await?;
    let jobs: Vec<Uuid> = found.into_iter().map(|(id,)| id).collect();
    requeue(&mut tx, &jobs, model).await?;
    tx.commit().await?;
    yn_core::log::info("reembed_queued", serde_json::json!({"jobs": jobs.len()}));
    Ok(jobs.len())
}

/// What a development install is given to start its shared model with.
pub struct Start {
    /// The test provider, when it is running. It is granted to the shared model.
    pub test_url: Option<String>,
    /// An OpenRouter key: the configured default model is then the shared one.
    pub key: Option<String>,
}

struct Seed<'a> {
    name: &'a str,
    base_url: &'a str,
    model: &'a str,
    reasoning: bool,
    key: Option<&'a str>,
}

impl Start {
    fn seed<'a>(&'a self, limits: &'a Limits) -> Option<Seed<'a>> {
        let test = |base_url| Seed { name: "Test provider", base_url, model: "fake", reasoning: false, key: None };
        let real = |key| Seed {
            name: &limits.default_model_name,
            base_url: &limits.default_model_url,
            model: &limits.default_model_id,
            reasoning: limits.default_model_reasoning,
            key: Some(key),
        };
        self.key.as_deref().map(real).or_else(|| self.test_url.as_deref().map(test))
    }

    /// Whether the saved model is one that starting up could have written, so may write over.
    fn wrote(&self, limits: &Limits, base_url: &str, model: &str) -> bool {
        let default = base_url == limits.default_model_url && model == limits.default_model_id;
        default || self.test_url.as_deref() == Some(base_url)
    }
}

const SAVE_SHARED: &str = "INSERT INTO endpoint
    (id, name, base_url, model, context_tokens, vision, reasoning, key_cipher, key_version)
    VALUES ($1, $2, $3, $4, $5, false, $6, $7, $8)
    ON CONFLICT (id) DO UPDATE SET name = $2, base_url = $3, model = $4, context_tokens = $5, vision = false,
      reasoning = $6, key_cipher = $7, key_version = $8, revision = endpoint.revision + 1";

async fn save_shared(db: &PgPool, vault: &Vault, id: Uuid, seed: &Seed<'_>, context: i32) -> Result<()> {
    let bound = model_key_binding(None, id, seed.base_url);
    let (cipher, version) = seed.key.map(|k| vault.encrypt(k, &bound)).transpose()?.unzip();
    let query = sqlx::query(SAVE_SHARED).bind(id).bind(seed.name).bind(seed.base_url).bind(seed.model);
    query.bind(context).bind(seed.reasoning).bind(cipher).bind(version).execute(db).await?;
    yn_core::log::info("shared_model_set", serde_json::json!({"target_id": id}));
    Ok(())
}

async fn grant_url(db: &PgPool, url: &str) -> Result<()> {
    let (_, url) = yn_core::netguard::normalize(url)?;
    grant(db, "shared", &yn_core::netguard::host_of(&url), url.port_or_known_default().unwrap_or_default()).await
}

/// Sets the shared model if there is none. A key also replaces the test provider's model, or an
/// earlier one of its own. A model an admin chose is left alone.
pub async fn start_shared_model(db: &PgPool, limits: &Limits, vault: &Vault, start: &Start) -> Result<()> {
    if let Some(url) = &start.test_url {
        grant_url(db, url).await?;
    }
    let find = "SELECT id, base_url, model FROM endpoint WHERE account_id IS NULL";
    let old: Option<(Uuid, String, String)> = sqlx::query_as(find).fetch_optional(db).await?;
    let replace = old.as_ref().is_none_or(|(_, url, model)| start.key.is_some() && start.wrote(limits, url, model));
    let Some(seed) = start.seed(limits).filter(|_| replace) else {
        return Ok(());
    };
    let id = old.map_or_else(Uuid::new_v4, |(id, ..)| id);
    save_shared(db, vault, id, &seed, limits.default_model_context).await
}
