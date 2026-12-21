//! Who is asking the gateway to call a model: a person, by their session, or the worker on a job's
//! behalf, by its lease. Only the internal listener takes a lease.

use crate::db::{self, Tx};
use crate::error::{Error, Result};
use crate::web::Session;
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use sqlx::PgPool;

pub const LEASE_HEADER: &str = "x-job-lease";

#[derive(Clone)]
pub enum Caller {
    Session(String),
    Lease(String),
}

impl Caller {
    /// A transaction that states this secret, for the database to check.
    pub async fn begin(&self, db: &PgPool) -> Result<Tx> {
        match self {
            Self::Session(token) => db::as_session(db, token).await,
            Self::Lease(lease) => db::as_lease(db, lease).await,
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Caller {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self> {
        let lease = parts.headers.get(LEASE_HEADER).and_then(|v| v.to_str().ok());
        if let Some(lease) = lease {
            return Ok(Self::Lease(lease.to_owned()));
        }
        Session::from_request_parts(parts, state).await.map(|Session(token)| Self::Session(token))
    }
}
