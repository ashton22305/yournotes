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
use std::time::Duration;
use uuid::Uuid;

pub struct Api {
    pub limits: Limits,
    pub db: PgPool,
    pub blobs: Blobs,
    pub queue: Queue,
    pub embedder: Embedder,
    pub gateway_url: String,
    pub http: reqwest::Client,
    pub max_file_bytes: u64,
    pub max_question_chars: usize,
    pub answer_timeout: Duration,
    pub embed_timeout: Duration,
    pub query_prefix: String,
    pub min_similarity: f64,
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
    super::content::routes().merge(super::chat::routes()).with_state(state)
}
