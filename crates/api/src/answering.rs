//! How the api has a question answered: searched, drafted and checked by `yn_answers`, behind a
//! trait, so that conversations can be tested without a database, a file store or an embedder.

use sqlx::PgPool;
use std::future::Future;
use yn_answers::answer::{self, Question, Search, Stage};
use yn_answers::grounding::VerifiedAnswer;
use yn_core::config::Limits;
use yn_core::error::Result;
use yn_core::llm::{Chat, Embedder};
use yn_core::model_client::ModelInfo;
use yn_core::storage::Blobs;

/// A question, the limits it is answered within and what is known of the model.
pub struct Asking<'a> {
    pub limits: &'a Limits,
    pub info: &'a ModelInfo,
    pub question: Question<'a>,
}

pub trait Answers: Send + Sync {
    fn answer<C: Chat>(
        &self,
        asking: Asking<'_>,
        model: &C,
        progress: impl Fn(Stage, Option<usize>) + Send + Sync,
    ) -> impl Future<Output = Result<VerifiedAnswer>> + Send;
}

/// Answers from the passages in the database and their pictures in the file store.
pub struct Searcher {
    pub db: PgPool,
    pub blobs: Blobs,
    pub embedder: Embedder,
}

impl Answers for Searcher {
    async fn answer<C: Chat>(
        &self,
        asking: Asking<'_>,
        model: &C,
        progress: impl Fn(Stage, Option<usize>) + Send + Sync,
    ) -> Result<VerifiedAnswer> {
        let Asking { limits, info, question } = asking;
        let (db, blobs, embedder, sees) = (&self.db, &self.blobs, &self.embedder, info.vision);
        let search = Search { db, blobs, embedder, limits, sees };
        answer::answer(&search, model, info.context_size, question, progress).await
    }
}
