//! What every Postgres adapter shares: credential-scoped transactions and error mapping.
//!
//! Adapters never run a query on content outside a transaction from [`begin`].

#[cfg(feature = "testing")]
pub mod testing;

use sqlx::{PgPool, Postgres, Transaction};
use yn_contracts::secret::{Credential, LeaseToken, SessionToken};
use yn_contracts::{Dependency, Error, Result};

pub type Tx = Transaction<'static, Postgres>;

pub static MIGRATIONS: sqlx::migrate::Migrator = sqlx::migrate!("../../migrations");
pub const BOOTSTRAP: &str = include_str!("../../../deploy/db/bootstrap.sql");

pub fn db_error(error: sqlx::Error) -> Error {
    match &error {
        sqlx::Error::RowNotFound => Error::NotFound,
        sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed | sqlx::Error::Io(_) => {
            Error::Unavailable(Dependency::Database)
        }
        sqlx::Error::Database(db) => match db.code().as_deref() {
            Some("YN001") => Error::LeaseLost,
            Some("23505") => Error::Conflict("That already exists.".into()),
            // A composite key pointing at a row the caller does not own.
            Some("23503") => Error::NotFound,
            // The code only: Postgres messages can quote row values.
            code => Error::Internal(format!("database error {}", code.unwrap_or("unknown"))),
        },
        _ => Error::Internal("database client error".into()),
    }
}

/// Starts a transaction scoped to the credential, and rejects it if it is not live.
/// The settings end with the transaction, so a pooled connection retains nothing.
pub async fn begin(pool: &PgPool, who: &Credential) -> Result<Tx> {
    let (session, lease, dead) = match who {
        Credential::Session(t) => (t.expose(), "", Error::Unauthenticated),
        Credential::Lease(t) => ("", t.expose(), Error::LeaseLost),
    };
    if session.is_empty() && lease.is_empty() {
        return Err(dead);
    }
    let mut tx = pool.begin().await.map_err(db_error)?;
    // Bound parameters, so tokens never appear in pg_stat_activity or statement logs.
    sqlx::query("SELECT set_config('app.session', $1, true), set_config('app.lease', $2, true)")
        .bind(session)
        .bind(lease)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
    let user: Option<uuid::Uuid> = sqlx::query_scalar("SELECT current_user_id()")
        .fetch_one(&mut *tx)
        .await
        .map_err(db_error)?;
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

/// For a worker write: locks the job row, so a worker that lost its lease cannot commit.
pub async fn begin_fenced(pool: &PgPool, token: &LeaseToken) -> Result<Tx> {
    let mut tx = begin_lease(pool, token).await?;
    sqlx::query("SELECT assert_lease()")
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
    Ok(tx)
}
