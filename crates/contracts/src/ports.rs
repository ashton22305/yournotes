//! Ports. The comment on each names who implements it and who consumes it.
//!
//! Rules for every port:
//! * Identity is a token. A port never takes a user id as authority.
//! * A bad session is `Unauthenticated`, a dead lease is `LeaseLost`, and someone else's row is `NotFound`.
//! * Implementations are `Send + Sync` and are shared as `Arc<dyn Port>`.

use crate::Result;
use crate::grounding::{Evidence, VerifiedAnswer};
use crate::ids::*;
use crate::model::*;
use crate::secret::*;
use crate::wire::{ChatRequest, ChatResponse, ParsedDocument};
use async_trait::async_trait;
use bytes::Bytes;
use futures::stream::BoxStream;
use std::time::Duration;
use time::OffsetDateTime;

pub type ByteStream = BoxStream<'static, Result<Bytes>>;

// ======== auth

/// What login needs. Never leaves the auth service.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredAccount {
    pub account: AccountView,
    pub password_hash: String,
    pub disabled: bool,
}

impl std::fmt::Debug for StoredAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredAccount")
            .field("account", &self.account)
            .finish_non_exhaustive()
    }
}

/// Implemented by `store-auth`; consumed by `auth`.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait AuthStore: Send + Sync {
    /// One transaction: consume a live invite, create the account and its first session.
    /// Bad, used or expired invite: `Invalid`. Taken login: `Conflict`, and the invite stays unused.
    async fn accept_invite(
        &self,
        invite: &InviteToken,
        login: &str,
        password_hash: &str,
        session: &SessionToken,
        expires: OffsetDateTime,
    ) -> Result<AccountView>;
    /// `None` for an unknown login.
    async fn account_by_login(&self, login: &str) -> Result<Option<StoredAccount>>;
    async fn create_session(&self, user: UserId, session: &SessionToken, expires: OffsetDateTime) -> Result<()>;
    /// The account behind a live session of an enabled account.
    async fn account_by_session(&self, session: &SessionToken) -> Result<StoredAccount>;
    /// Idempotent.
    async fn delete_session(&self, session: &SessionToken) -> Result<()>;
    /// One transaction: set the hash and delete all of that account's sessions.
    async fn change_password(&self, session: &SessionToken, password_hash: &str) -> Result<()>;
}

// ======== API persistence

/// Implemented by `store-content`; consumed by `api-content`.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait NotebookStore: Send + Sync {
    /// Newest first.
    async fn list_notebooks(&self, session: &SessionToken) -> Result<Vec<NotebookView>>;
    async fn create_notebook(&self, session: &SessionToken, name: &str) -> Result<NotebookView>;
    async fn notebook(&self, session: &SessionToken, id: NotebookId) -> Result<NotebookView>;
    async fn rename_notebook(&self, session: &SessionToken, id: NotebookId, name: &str) -> Result<NotebookView>;
    async fn delete_notebook(&self, session: &SessionToken, id: NotebookId) -> Result<()>;
}

/// Implemented by `store-content`; consumed by `api-content`.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait SourceStore: Send + Sync {
    /// `NotFound` for a notebook the caller cannot see.
    async fn list_sources(&self, session: &SessionToken, notebook: NotebookId) -> Result<Vec<SourceView>>;
    /// One transaction: source, blob rows and ingest job. Checks the session before reading the
    /// body. A stream error rolls everything back and is returned unchanged. Same bytes already
    /// in this notebook: `Conflict`. Over the file limit: `TooLarge`.
    async fn create_source(&self, session: &SessionToken, source: NewSource, body: ByteStream) -> Result<SourceView>;
    async fn source(&self, session: &SessionToken, id: SourceId) -> Result<SourceView>;
    async fn update_source(&self, session: &SessionToken, id: SourceId, patch: SourcePatch) -> Result<SourceView>;
    /// Also cancels its unfinished job.
    async fn delete_source(&self, session: &SessionToken, id: SourceId) -> Result<()>;
    async fn original(&self, session: &SessionToken, id: SourceId) -> Result<(SourceView, ByteStream)>;
    async fn job(&self, session: &SessionToken, id: JobId) -> Result<JobView>;
    /// `NotFound` if it is not the caller's. Finished already: `Conflict`.
    async fn cancel_job(&self, session: &SessionToken, id: JobId) -> Result<()>;
}

/// Implemented by `store-chat`; consumed by `api-chat` and `answer`.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait ConversationStore: Send + Sync {
    /// Newest first.
    async fn list_conversations(&self, session: &SessionToken, notebook: NotebookId) -> Result<Vec<ConversationView>>;
    /// Every id must be a source in this notebook, else `Invalid`.
    async fn create_conversation(
        &self,
        session: &SessionToken,
        notebook: NotebookId,
        source_ids: Vec<SourceId>,
    ) -> Result<ConversationView>;
    async fn conversation(&self, session: &SessionToken, id: ConversationId) -> Result<ConversationView>;
    /// Oldest first.
    async fn messages(&self, session: &SessionToken, id: ConversationId) -> Result<Vec<MessageView>>;
    /// The conversation's selection restricted to ready sources. An empty selection means all
    /// ready sources; a selection with none ready returns an empty list, never "all".
    async fn ready_scope(&self, session: &SessionToken, id: ConversationId) -> Result<Vec<SourceId>>;
    async fn context_tokens(&self, session: &SessionToken, endpoint: EndpointId) -> Result<u32>;
    /// One transaction: question, answer and citations. Returns the assistant message.
    async fn save_exchange(
        &self,
        session: &SessionToken,
        id: ConversationId,
        question: &str,
        answer: VerifiedAnswer,
        keyword_only: bool,
    ) -> Result<MessageView>;
}

/// Implemented by `store-search`; consumed by `retrieval`. Only ready sources are ever returned.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait PassageSearch: Send + Sync {
    /// OR of the question's terms, stemmed. Any text is valid input. Stop words only: empty.
    async fn keyword(&self, who: &Credential, scope: &Scope, text: &str, limit: u32) -> Result<Vec<ScoredPassage>>;
    /// Exact cosine search.
    async fn vector(
        &self,
        who: &Credential,
        scope: &Scope,
        embedding: &[f32],
        limit: u32,
    ) -> Result<Vec<ScoredPassage>>;
    /// Passages at seq +/- 1 of each given id, in scope, excluding the given ids.
    async fn neighbors(&self, who: &Credential, scope: &Scope, of: &[ChunkId]) -> Result<Vec<Passage>>;
}

// ======== worker persistence

/// Implemented by `store-jobs`; consumed by `worker`.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait JobQueue: Send + Sync {
    async fn claim(&self) -> Result<Option<LeaseToken>>;
    async fn renew(&self, lease: &LeaseToken) -> Result<()>;
    /// Requeue after a temporary failure. Does not count as an attempt.
    async fn release(&self, lease: &LeaseToken, delay: Duration, reason: &str) -> Result<()>;
}

/// Implemented by `store-jobs`; consumed by `ingest`.
/// Every write asserts the lease and saves the checkpoint in the same transaction.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait IngestStore: Send + Sync {
    /// Also marks the source `processing`. A deleted source: `NotFound`.
    async fn load(&self, lease: &LeaseToken) -> Result<IngestJob>;
    async fn file(&self, lease: &LeaseToken) -> Result<Bytes>;
    /// Replaces earlier segments and chunks, sets `parsed` and `chunks_total`, zeroes `chunks_embedded`.
    async fn save_parsed(&self, lease: &LeaseToken, segments: Vec<Segment>, chunks: Vec<NewChunk>) -> Result<()>;
    /// In seq order.
    async fn unembedded(&self, lease: &LeaseToken, limit: u32) -> Result<Vec<PendingEmbedding>>;
    async fn save_embeddings(&self, lease: &LeaseToken, model: &str, rows: Vec<(ChunkId, Vec<f32>)>) -> Result<()>;
    /// Source `ready` and job `done`, together. `Conflict` if any chunk lacks an embedding.
    async fn publish(&self, lease: &LeaseToken) -> Result<()>;
    /// Source `failed` and job `failed`, together. `reason` is shown to the user.
    async fn fail(&self, lease: &LeaseToken, reason: &str) -> Result<()>;
}

// ======== processing

/// Implemented by `chunking`; consumed by `ingest`. Pure.
#[cfg_attr(feature = "mocks", mockall::automock)]
pub trait Chunker: Send + Sync {
    fn chunk(&self, segments: &[Segment]) -> Vec<NewChunk>;
}

/// Implemented by `clients`; consumed by `ingest`.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait Parser: Send + Sync {
    /// Unparseable file: `Invalid`. Service down or parser crash: `Unavailable(Parser)`.
    async fn parse(&self, media_type: &str, file: Bytes) -> Result<ParsedDocument>;
}

/// Implemented by `clients`; consumed by `ingest` and `retrieval`. Adds the model's prefixes itself.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait Embedder: Send + Sync {
    /// Same length and order as the input.
    async fn documents(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
    async fn query(&self, text: &str) -> Result<Vec<f32>>;
}

/// Implemented by `clients` (over HTTP) and by `gateway` (the real thing); consumed by `grounding`
/// and `answer`.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait ChatModel: Send + Sync {
    async fn chat(&self, caller: &ModelCaller, request: ChatRequest) -> Result<ChatResponse>;
}

/// Implemented by `retrieval`; consumed by `answer`.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait Retriever: Send + Sync {
    async fn retrieve(&self, who: &Credential, scope: &Scope, query: &str, budget_tokens: usize) -> Result<Retrieval>;
}

/// Implemented by `api-chat`; consumed by `answer` and `grounding`.
#[cfg_attr(feature = "mocks", mockall::automock)]
pub trait ProgressSink: Send + Sync {
    fn report(&self, progress: Progress);
}

/// Implemented by `grounding`; consumed by `answer`.
/// Draft, check quotes, verify, repair once, seal. A failed verifier call is an error.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait Grounder: Send + Sync {
    async fn ground(
        &self,
        caller: &ModelCaller,
        question: &str,
        evidence: &Evidence,
        progress: std::sync::Arc<dyn ProgressSink>,
    ) -> Result<VerifiedAnswer>;
}

/// Implemented by `answer`; consumed by `api-chat`.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait Answerer: Send + Sync {
    /// Returns only after saving. On error nothing is saved.
    async fn answer(
        &self,
        session: &SessionToken,
        request: AskRequest,
        progress: std::sync::Arc<dyn ProgressSink>,
    ) -> Result<MessageView>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobRun {
    Finished,
    Retry { after: Duration },
}

/// Implemented by `ingest`; consumed by `worker`.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait JobHandler: Send + Sync {
    /// Handles permanent failures itself. Lost lease: `Err(LeaseLost)`.
    async fn run(&self, lease: &LeaseToken) -> Result<JobRun>;
}

// ======== gateway

/// Implemented by `store-endpoints`; consumed by `gateway`.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait EndpointStore: Send + Sync {
    /// For building a key binding before insert.
    async fn user_id(&self, session: &SessionToken) -> Result<UserId>;
    async fn list_endpoints(&self, session: &SessionToken) -> Result<Vec<EndpointRecord>>;
    async fn endpoint(&self, session: &SessionToken, id: EndpointId) -> Result<EndpointRecord>;
    /// The one endpoint pinned to the job. None pinned or deleted: `NotFound`. Dead lease: `LeaseLost`.
    async fn leased_endpoint(&self, lease: &LeaseToken) -> Result<EndpointRecord>;
    async fn insert_endpoint(&self, session: &SessionToken, record: EndpointRecord) -> Result<()>;
    async fn update_endpoint(&self, session: &SessionToken, record: EndpointRecord) -> Result<()>;
    async fn delete_endpoint(&self, session: &SessionToken, id: EndpointId) -> Result<()>;
    /// Only the caller's own.
    async fn private_grants(&self, who: &Credential) -> Result<Vec<PrivateGrant>>;
}

/// Implemented by `vault`; consumed by `gateway`.
#[cfg_attr(feature = "mocks", mockall::automock)]
pub trait KeyVault: Send + Sync {
    fn seal(&self, binding: &KeyBinding, key: &ApiKey) -> Result<SealedKey>;
    /// Any change to the binding or bytes fails with `Internal`.
    fn open(&self, binding: &KeyBinding, sealed: &SealedKey) -> Result<ApiKey>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutboundRequest {
    pub url: String,
    pub grants: Vec<PrivateGrant>,
    pub bearer: Option<ApiKey>,
    pub body: Bytes,
    pub timeout: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutboundResponse {
    pub status: u16,
    pub body: Bytes,
}

/// Implemented by `netguard`; consumed by `openai` and `gateway`. The only way out to a model.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait Outbound: Send + Sync {
    /// Policy check without sending. Used when an endpoint is saved.
    async fn check(&self, url: &str, grants: &[PrivateGrant]) -> Result<()>;
    /// Re-checks, pins the address, refuses redirects, caps the response size.
    async fn post_json(&self, request: OutboundRequest) -> Result<OutboundResponse>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpstreamTarget {
    pub base_url: String,
    pub model: String,
    pub key: Option<ApiKey>,
    pub grants: Vec<PrivateGrant>,
    pub capabilities: Capabilities,
}

/// Implemented by `openai`; consumed by `gateway`.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait Upstream: Send + Sync {
    async fn chat(&self, target: &UpstreamTarget, request: ChatRequest) -> Result<ChatResponse>;
    /// Synthetic input only. An error means plain chat does not work.
    async fn probe(&self, target: &UpstreamTarget) -> Result<Capabilities>;
}
