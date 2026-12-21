//! api: your notebooks, files and questions. It never holds a model key, creates a session or
//! claims a job.

use crate::answering::{Answers, Searcher};
use crate::store::{PgStore, Store, Transaction};
use axum::Router;
use std::sync::Arc;
use uuid::Uuid;
use yn_core::config::Limits;
use yn_core::error::{Error, Result};
use yn_core::model_client::{GatewayClient, ModelGateway};
use yn_core::storage::{BlobStore, Blobs, JobQueue, Queue};
use yn_fetcher::fetcher::{Fetch, FetcherClient};

/// What the api stands on: the database, and the services it calls.
pub trait Parts: 'static {
    type Store: Store + 'static;
    type Blobs: BlobStore + 'static;
    type Queue: JobQueue + 'static;
    type Gateway: ModelGateway + 'static;
    type Fetcher: Fetch + 'static;
    type Answers: Answers + 'static;
}

/// The real ones.
pub struct Live;

impl Parts for Live {
    type Store = PgStore;
    type Blobs = Blobs;
    type Queue = Queue;
    type Gateway = GatewayClient;
    type Fetcher = FetcherClient;
    type Answers = Searcher;
}

/// A transaction of the api's store.
pub type TxOf<P> = <<P as Parts>::Store as Store>::Tx;

pub struct Api<P: Parts = Live> {
    pub limits: Limits,
    pub store: P::Store,
    pub blobs: P::Blobs,
    pub queue: P::Queue,
    pub gateway: P::Gateway,
    pub fetcher: P::Fetcher,
    pub answers: P::Answers,
}

impl<P: Parts> Api<P> {
    /// The signed-in account, which only the database can say.
    pub async fn signed_in(&self, tx: &mut TxOf<P>) -> Result<Uuid> {
        let id = tx.account().await?.ok_or_else(Error::unauthenticated)?;
        yn_core::log::set_account(id);
        Ok(id)
    }

    /// A transaction as the signed-in caller.
    pub(crate) async fn session(&self, token: &str) -> Result<TxOf<P>> {
        let mut tx = self.store.begin(token).await?;
        self.signed_in(&mut tx).await?;
        Ok(tx)
    }
}

pub fn router<P: Parts>(state: Arc<Api<P>>) -> Router {
    let notes = crate::notes::routes(&state.limits);
    let router = crate::content::routes().merge(crate::links::routes()).merge(crate::chat::routes());
    router.merge(crate::quizzes::routes()).merge(notes).with_state(state)
}
