//! What every Postgres adapter shares: credential-scoped transactions and error mapping.
//!
//! Adapters never run a query on content outside a transaction from [`begin`]. The database,
//! not this crate, enforces isolation and fencing (migrations/0002): a transaction with a dead
//! credential sees nothing and writes nothing, and a worker writes only under its live lease.

#[cfg(feature = "testing")]
pub mod testing;

use sqlx::{PgPool, Postgres, Transaction};
use yn_contracts::secret::{Credential, LeaseToken, SessionToken};
use yn_contracts::{Dependency, Error, Result};

pub type Tx = Transaction<'static, Postgres>;

pub static MIGRATIONS: sqlx::migrate::Migrator = sqlx::migrate!("../../migrations");
pub const BOOTSTRAP: &str = include_str!("../../../deploy/db/bootstrap.sql");

pub const DUPLICATE_FILE: &str = "That file is already in this notebook.";
pub const OVER_QUOTA: &str = "You've used all your storage. Delete some files first.";
pub const TOO_MANY_UPLOADS: &str = "Wait for your other uploads to finish.";
pub const CITED_FILE_GONE: &str = "A file used for this answer was deleted. Ask again.";
pub const ALREADY_FINISHED: &str = "That has already finished.";
pub const NOT_INGESTED: &str = "That file isn't fully processed yet.";
pub const EMPTY_FILE: &str = "That file is empty.";

/// Maps an error from a transaction begun with a session. See [`lease_db_error`] for leases.
///
/// Only codes are read, never messages that could quote row values, with one exception: 42501
/// is a dead credential (row security refused the row, or a function found no caller) unless
/// Postgres says "permission denied", which is a missing grant and so a bug.
pub fn db_error(error: sqlx::Error) -> Error {
    match &error {
        sqlx::Error::RowNotFound => Error::NotFound,
        sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed | sqlx::Error::Io(_) | sqlx::Error::Tls(_) => {
            Error::Unavailable(Dependency::Database)
        }
        sqlx::Error::Database(db) => {
            let code = db.code();
            let code = code.as_deref().unwrap_or("");
            match code {
                "42501" if db.message().starts_with("permission denied") => {
                    Error::Internal("database error 42501 (missing grant)".into())
                }
                "42501" => Error::Unauthenticated,
                "YN001" => Error::LeaseLost,
                "YN002" => Error::TooLarge,
                "YN003" => Error::Conflict(OVER_QUOTA.into()),
                "YN004" => Error::Conflict(DUPLICATE_FILE.into()),
                "YN005" => Error::Conflict(CITED_FILE_GONE.into()),
                "YN006" => Error::Conflict(NOT_INGESTED.into()),
                "YN007" => Error::NotFound,
                "YN008" => Error::Conflict(TOO_MANY_UPLOADS.into()),
                "YN009" => Error::Conflict(ALREADY_FINISHED.into()),
                "YN011" => Error::Invalid(EMPTY_FILE.into()),
                "23505" => Error::Conflict("That already exists.".into()),
                // Every foreign key cascades or nulls, so this is a parent the caller cannot see.
                "23503" => Error::NotFound,
                _ if is_transient(code) => Error::Unavailable(Dependency::Database),
                _ => Error::Internal(format!(
                    "database error {}",
                    if code.is_empty() { "unknown" } else { code }
                )),
            }
        }
        _ => Error::Internal("database client error".into()),
    }
}

/// [`db_error`] for a transaction begun with a lease: a dead credential is `LeaseLost`.
pub fn lease_db_error(error: sqlx::Error) -> Error {
    match db_error(error) {
        Error::Unauthenticated => Error::LeaseLost,
        other => other,
    }
}

/// Retrying the whole transaction may succeed: shutdown, restart, connection loss, too many
/// connections, serialization failure or deadlock.
pub fn is_transient(code: &str) -> bool {
    matches!(
        code,
        "57P01" | "57P02" | "57P03" | "53300" | "40001" | "40P01" | "55P03"
    ) || code.starts_with("08")
}

/// Starts a transaction scoped to the credential, and rejects it if it is not live.
/// The settings end with the transaction, so a pooled connection retains nothing.
pub async fn begin(pool: &PgPool, who: &Credential) -> Result<Tx> {
    let (session, lease, dead, map): (_, _, _, fn(sqlx::Error) -> Error) = match who {
        Credential::Session(t) => (t.expose(), "", Error::Unauthenticated, db_error),
        Credential::Lease(t) => ("", t.expose(), Error::LeaseLost, lease_db_error),
    };
    if session.is_empty() && lease.is_empty() {
        return Err(dead);
    }
    let mut tx = pool.begin().await.map_err(map)?;
    // Bound parameters, so tokens never appear in pg_stat_activity or statement logs.
    sqlx::query("SELECT set_config('app.session', $1, true), set_config('app.lease', $2, true)")
        .bind(session)
        .bind(lease)
        .execute(&mut *tx)
        .await
        .map_err(map)?;
    let user: Option<uuid::Uuid> = sqlx::query_scalar("SELECT current_user_id()")
        .fetch_one(&mut *tx)
        .await
        .map_err(map)?;
    if user.is_none() {
        return Err(dead);
    }
    Ok(tx)
}

pub async fn begin_session(pool: &PgPool, token: &SessionToken) -> Result<Tx> {
    begin(pool, &Credential::Session(token.clone())).await
}

pub async fn begin_lease(pool: &PgPool, token: &LeaseToken) -> Result<Tx> {
    begin(pool, &Credential::Lease(token.clone())).await
}
