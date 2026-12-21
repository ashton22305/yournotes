//! api: your notebooks, files and questions. It never holds a model key, creates a session or
//! claims a job.

use axum::Router;
use sqlx::PgPool;
use std::sync::Arc;
use uuid::Uuid;
use yn_core::config::Limits;
use yn_core::db::Tx;
use yn_core::error::{Error, Result};
use yn_core::llm::Embedder;
use yn_core::storage::{Blobs, Queue};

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
        yn_core::log::set_account(id);
        Ok(id)
    }
}

pub fn router(state: Arc<Api>) -> Router {
    let notes = crate::notes::routes(&state.limits);
    let router = crate::content::routes().merge(crate::links::routes()).merge(crate::chat::routes());
    router.merge(crate::quizzes::routes()).merge(notes).with_state(state)
}
