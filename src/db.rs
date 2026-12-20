//! Every repository call runs in a transaction that states who is asking with a secret the
//! database checks. No service ever says which user it is acting for.

use crate::error::{Code, Dependency, Error, Result};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{PgPool, Postgres, Transaction};
use std::str::FromStr;
use std::time::Duration;

pub type Tx = Transaction<'static, Postgres>;

pub fn pool(url: &str, max: u32) -> Result<PgPool> {
    let options = PgConnectOptions::from_str(url).map_err(|_| Error::internal("bad database URL"))?;
    Ok(PgPoolOptions::new()
        .max_connections(max)
        .acquire_timeout(Duration::from_secs(crate::config::Limits::load().db_acquire_seconds))
        .connect_lazy_with(options))
}

pub async fn as_session(pool: &PgPool, token: &str) -> Result<Tx> {
    with_setting(pool, "app.session", token).await
}

pub async fn as_lease(pool: &PgPool, lease: &str) -> Result<Tx> {
    with_setting(pool, "app.lease", lease).await
}

async fn with_setting(pool: &PgPool, name: &str, value: &str) -> Result<Tx> {
    let mut tx = pool.begin().await?;
    // Transaction-local, so a pooled connection keeps nothing.
    sqlx::query("SELECT set_config($1, $2, true)")
        .bind(name)
        .bind(value)
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        let Some(db) = e.as_database_error() else {
            return match e {
                sqlx::Error::RowNotFound => Error::not_found(),
                sqlx::Error::Io(_) | sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed => {
                    Error::unavailable(Dependency::Database)
                }
                other => Error::internal(format!("database: {other}")),
            };
        };
        match db.code().as_deref() {
            Some("YN001") => Error::lease_lost(),
            Some("YN002") => Error::too_large(),
            Some("YN003") => Error::conflict("You're out of storage. Delete a file to make room."),
            Some("YN004") => Error::conflict("That file is already in this notebook."),
            Some("YN005") => Error::conflict("A file this answer used was just deleted. Ask again."),
            Some("YN007") => Error::not_found(),
            Some("YN008") => Error::conflict("Wait for your other uploads to finish."),
            Some("YN011") => Error::invalid("That file is empty."),
            Some("42501") if db.message() == "no live credential" => Error::unauthenticated(),
            code => {
                // The constraint name, never the values.
                let mut out = Error::new(Code::Internal, "Something went wrong.");
                out.detail = format!("database error {code:?} {:?}", db.constraint());
                out
            }
        }
    }
}
