//! Every repository call runs in a transaction that states who is asking with a secret the
//! database checks. No service ever says which user it is acting for.

use crate::error::{Code, Dependency, Error, Result};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{PgPool, Postgres, Transaction};
use std::str::FromStr;
use std::time::Duration;

pub type Tx = Transaction<'static, Postgres>;

pub fn pool(url: &str, max: u32, acquire_seconds: u64) -> Result<PgPool> {
    let options = PgConnectOptions::from_str(url).map_err(|_| Error::internal("bad database URL"))?;
    Ok(PgPoolOptions::new()
        .max_connections(max)
        .acquire_timeout(Duration::from_secs(acquire_seconds))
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
    sqlx::query("SELECT set_config($1, $2, true)").bind(name).bind(value).execute(&mut *tx).await?;
    Ok(tx)
}

impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        match e.as_database_error() {
            Some(db) => from_database(db),
            None => from_driver(e),
        }
    }
}

fn from_driver(e: sqlx::Error) -> Error {
    match e {
        sqlx::Error::RowNotFound => Error::not_found(),
        sqlx::Error::Io(_) | sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed => {
            Error::unavailable(Dependency::Database)
        }
        other => Error::internal(format!("database: {other}")),
    }
}

/// What the database's own error codes mean to the person (docs/contracts.md).
fn known_code(code: &str, message: &str) -> Option<Error> {
    Some(match code {
        "YN001" => Error::lease_lost(),
        "YN002" => Error::too_large(),
        "YN003" => Error::conflict("You're out of storage. Delete a file or note to make room."),
        "YN004" => Error::conflict("That file is already in this notebook."),
        "YN005" => Error::conflict("A file or note this answer used was just deleted or changed. Ask again."),
        "YN007" => Error::not_found(),
        "YN008" => Error::conflict("Wait for your other uploads to finish."),
        "YN011" => Error::invalid("That file is empty."),
        "YN012" => Error::conflict("Choose a model in Settings before making a quiz."),
        "YN013" => Error::invalid("Choose files and notes that are ready."),
        "YN014" => Error::conflict("Wait for your other quiz to be made, or delete it."),
        "YN015" => Error::conflict("That link is already in this notebook."),
        "YN016" => Error::conflict("That link is still being read."),
        "42501" if message == "no live credential" => Error::unauthenticated(),
        _ => return None,
    })
}

fn from_database(db: &dyn sqlx::error::DatabaseError) -> Error {
    let code = db.code();
    if let Some(known) = code.as_deref().and_then(|c| known_code(c, db.message())) {
        return known;
    }
    // The constraint name, never the values.
    let mut out = Error::new(Code::Internal, "Something went wrong.");
    out.detail = format!("database error {:?} {:?}", code.as_deref(), db.constraint());
    out
}

#[cfg(test)]
mod driver_errors {
    use super::*;
    use crate::error::Code;

    #[test]
    fn what_the_driver_says_becomes_what_the_person_is_told() {
        assert_eq!(from_driver(sqlx::Error::RowNotFound).code, Code::NotFound);
        assert_eq!(from_driver(sqlx::Error::PoolTimedOut).code, Code::Unavailable);
        assert_eq!(from_driver(sqlx::Error::PoolClosed).code, Code::Unavailable);
        assert_eq!(from_driver(sqlx::Error::WorkerCrashed).code, Code::Internal);
    }

    #[test]
    fn a_database_address_that_cannot_be_read_is_refused_before_any_connection() {
        assert!(pool("not a url", 1, 1).is_err());
    }
}
