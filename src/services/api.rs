//! api: your notebooks, files and questions. It never holds a model key, creates a session or
//! claims a job.

use crate::config::Limits;
use crate::db::Tx;
use crate::error::{Error, Result};
use crate::llm::Embedder;
use crate::storage::{Blobs, Queue};
use axum::Router;
use sqlx::PgPool;
use std::sync::Arc;
use uuid::Uuid;

pub struct Api {
    pub limits: Limits,
    pub db: PgPool,
    pub blobs: Blobs,
    pub queue: Queue,
    pub embedder: Embedder,
    pub gateway_url: String,
    pub fetcher_url: String,
    pub http: reqwest::Client,
}

impl Api {
    /// The signed-in account, which only the database can say.
    pub async fn signed_in(&self, tx: &mut Tx) -> Result<Uuid> {
        let (id,): (Option<Uuid>,) = sqlx::query_as("SELECT current_account()").fetch_one(&mut **tx).await?;
        let id = id.ok_or_else(Error::unauthenticated)?;
        crate::log::set_account(id);
        Ok(id)
    }
}

pub fn router(state: Arc<Api>) -> Router {
    let notes = super::notes::routes(&state.limits);
    let router = super::content::routes().merge(super::links::routes()).merge(super::chat::routes());
    router.merge(super::quizzes::routes()).merge(notes).with_state(state)
}
