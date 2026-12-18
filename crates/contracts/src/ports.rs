//! Ports. The comment on each names who implements it and who consumes it.
//!
//! Rules for every port:
//! * Identity is a token. A port never takes a user id as authority.
//! * No live session is `Unauthenticated`, also when it ends in the middle of a call. A dead
//!   lease is `LeaseLost`. Someone else's row is `NotFound`.
//! * Lists have the order stated on the method.
//! * Inputs are already validated by the router (`canon`); stores enforce limits again in SQL.
//! * Implementations are `Send + Sync` and are shared as `Arc<dyn Port>`.
//! * Which error each situation gets, and who retries, is in docs/contracts.md.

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

/// Implemented by `store-auth`; consumed by `auth`. Uses plain transactions as role `auth`
/// (which cannot call `current_user_id()`), hashing tokens with `canon::token_hash` and checking
/// expiry and `disabled` itself. Logins are already normalized.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait AuthStore: Send + Sync {
    /// One transaction: consume a live invite, create the account and its first session.
    /// Bad, used or expired invite: `Invalid("That invite link isn't valid.")`.
    /// Taken login: `Conflict`, and the invite stays unused.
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
    /// Creates the session only if, under a lock on the account row, it is enabled and its hash
    /// still equals `expected_hash`, so a login racing a password change or a disable creates
    /// nothing. Otherwise `Invalid("Wrong username or password.")`.
    async fn create_session(
        &self,
        login: &str,
        expected_hash: &str,
        session: &SessionToken,
        expires: OffsetDateTime,
    ) -> Result<AccountView>;
    /// The account behind a live session of an enabled account.
    async fn account_by_session(&self, session: &SessionToken) -> Result<StoredAccount>;
    /// Idempotent.
    async fn delete_session(&self, session: &SessionToken) -> Result<()>;
    /// One transaction, under a lock on the account row: if the hash still equals
    /// `expected_hash`, set the new one and delete all of the account's sessions. Otherwise
    /// `Conflict("Your password was just changed. Sign in again.")`.
    async fn change_password(&self, session: &SessionToken, expected_hash: &str, new_hash: &str) -> Result<()>;
    /// One transaction: consume a live reset token, set the hash, delete every session of that
    /// account. Bad, used or expired: `Invalid("That reset link isn't valid.")`.
    async fn reset_password(&self, token: &ResetToken, new_hash: &str) -> Result<AccountView>;
}

// ======== API persistence

/// Implemented by `store-content`; consumed by `api-content`.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait NotebookStore: Send + Sync {
    /// Newest first, then id.
    async fn list_notebooks(&self, session: &SessionToken) -> Result<Vec<NotebookView>>;
    async fn create_notebook(&self, session: &SessionToken, name: &str) -> Result<NotebookView>;
    async fn notebook(&self, session: &SessionToken, id: NotebookId) -> Result<NotebookView>;
    async fn rename_notebook(&self, session: &SessionToken, id: NotebookId, name: &str) -> Result<NotebookView>;
    /// Cancels the notebook's unfinished jobs first, in the same transaction (lock order).
    async fn delete_notebook(&self, session: &SessionToken, id: NotebookId) -> Result<()>;
}

/// Implemented by `store-content`; consumed by `api-content`.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait SourceStore: Send + Sync {
    /// Newest first, then id. Unfinished uploads are not listed.
    /// `NotFound` for a notebook the caller cannot see.
    async fn list_sources(&self, session: &SessionToken, notebook: NotebookId) -> Result<Vec<SourceView>>;
    /// Streams the body in short transactions, never one held open for the upload:
    /// 1. check the session, notebook and quota, and insert the source as `uploading`
    /// 2. append each `BLOB_PART_BYTES` part in its own transaction, checking the session
    /// 3. finalise atomically: hash, duplicate rule, quota again, status `queued`, ingest job
    ///
    /// A stream error, a dead session, an idle client or a refused finalise deletes the partial
    /// upload and is returned (stream errors unchanged). Duplicate of a ready, queued or processing file in
    /// this notebook: `Conflict("That file is already in this notebook.")`. A failed or
    /// cancelled copy is replaced. Over `MAX_FILE_BYTES`: `TooLarge`. Over quota:
    /// `Conflict("You've used all your storage. Delete some files first.")`.
    async fn create_source(&self, session: &SessionToken, source: NewSource, body: ByteStream) -> Result<SourceView>;
    /// An unfinished upload is `NotFound`, as it is unlisted.
    async fn source(&self, session: &SessionToken, id: SourceId) -> Result<SourceView>;
    async fn update_source(&self, session: &SessionToken, id: SourceId, patch: SourcePatch) -> Result<SourceView>;
    /// Cancels its unfinished job first, in the same transaction (lock order).
    async fn delete_source(&self, session: &SessionToken, id: SourceId) -> Result<()>;
    /// Reads one part per short transaction, so a slow client holds no connection.
    async fn original(&self, session: &SessionToken, id: SourceId) -> Result<(SourceView, ByteStream)>;
    async fn job(&self, session: &SessionToken, id: JobId) -> Result<JobView>;
    /// The job's source becomes `failed` with "Cancelled.". Finished already: `Conflict`.
    async fn cancel_job(&self, session: &SessionToken, id: JobId) -> Result<()>;
}

/// Implemented by `store-chat`; consumed by `api-chat` and `answer`.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait ConversationStore: Send + Sync {
    /// Newest first, then id. `NotFound` for a notebook the caller cannot see.
    async fn list_conversations(&self, session: &SessionToken, notebook: NotebookId) -> Result<Vec<ConversationView>>;
    /// `None` means all ready sources. Every id must be a source in this notebook, and
    /// `Some(empty)` is refused: both `Invalid`.
    async fn create_conversation(
        &self,
        session: &SessionToken,
        notebook: NotebookId,
        source_ids: Option<Vec<SourceId>>,
    ) -> Result<ConversationView>;
    async fn conversation(&self, session: &SessionToken, id: ConversationId) -> Result<ConversationView>;
    /// In order asked: each question followed by its answer. `NotFound` for someone else's.
    async fn messages(&self, session: &SessionToken, id: ConversationId) -> Result<Vec<MessageView>>;
    /// The selection split into ready and not ready. A deleted selected source is dropped.
    async fn ready_scope(&self, session: &SessionToken, id: ConversationId) -> Result<ReadyScope>;
    /// `NotFound` for a deleted endpoint.
    async fn context_tokens(&self, session: &SessionToken, endpoint: EndpointId) -> Result<u32>;
    /// One transaction, holding a lock on the conversation so exchanges never interleave:
    /// question (`answer.question()`), answer and citations, numbered in order. Re-checks every
    /// citation against the database: the chunk is in a ready source of the conversation's
    /// current selection and `grounding::is_saved_quote(chunk.body, quote)` holds. Title and
    /// locator are saved from the database. A cited chunk that is gone or out of scope:
    /// `Conflict("A file used for this answer was deleted. Ask again.")`.
    async fn save_exchange(
        &self,
        session: &SessionToken,
        id: ConversationId,
        answer: VerifiedAnswer,
        skipped: Vec<SkippedSource>,
        keyword_only: bool,
    ) -> Result<MessageView>;
}

/// Implemented by `store-search`; consumed by `retrieval` and `evals`. Only ready sources in the
/// scope are ever returned.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait PassageSearch: Send + Sync {
    /// OR of the question's terms, stemmed. Any text is valid. Stop words only: empty.
    /// Best first, ties by chunk id.
    async fn keyword(&self, who: &Credential, scope: &Scope, text: &str, limit: u32) -> Result<Vec<ScoredPassage>>;
    /// Exact cosine search. A zero or non-finite vector is `Invalid`. Best first, ties by id.
    async fn vector(
        &self,
        who: &Credential,
        scope: &Scope,
        embedding: &[f32],
        limit: u32,
    ) -> Result<Vec<ScoredPassage>>;
    /// Passages at seq +/- 1 of each given id, in scope, excluding the given ids. By source,
    /// then seq.
    async fn neighbors(&self, who: &Credential, scope: &Scope, of: &[ChunkId]) -> Result<Vec<Passage>>;
}

// ======== worker persistence

/// A claimed job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claimed {
    pub lease: LeaseToken,
    pub kind: JobKind,
}

/// Why a job goes back to the queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Release {
    /// A dependency is offline. Waits with `limits::backoff`, indefinitely.
    Waiting,
    /// The attempt failed. Counts toward `MAX_JOB_FAILURES`, then the job and its source fail.
    Failed,
    /// The worker is shutting down. Immediately claimable, counts nothing.
    Shutdown,
}

/// Implemented by `store-jobs`; consumed by `worker`.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait JobQueue: Send + Sync {
    async fn claim(&self) -> Result<Option<Claimed>>;
    async fn renew(&self, lease: &LeaseToken) -> Result<()>;
    /// `reason` is for logs; the database writes the student's words.
    async fn release(&self, lease: &LeaseToken, why: Release, reason: &str) -> Result<()>;
    /// Deletes uploads unfinished after `UPLOAD_ABANDONED_AFTER`. Run by the worker each minute.
    async fn sweep(&self) -> Result<u64>;
}

/// Implemented by `store-jobs`; consumed by `ingest`.
/// The database fences every write: none succeeds without the live lease, and a lease reaches
/// only its own job's source.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait IngestStore: Send + Sync {
    /// Also marks the source `processing`. A deleted source: `LeaseLost`.
    async fn load(&self, lease: &LeaseToken) -> Result<IngestJob>;
    /// The whole original. At most `MAX_FILE_BYTES`.
    async fn file(&self, lease: &LeaseToken) -> Result<Bytes>;
    /// Replaces earlier segments and chunks, sets `parsed` and `chunks_total`, zeroes
    /// `chunks_embedded`, and records the page and flagged-page counts.
    async fn save_parsed(&self, lease: &LeaseToken, segments: Vec<Segment>, chunks: Vec<NewChunk>) -> Result<()>;
    /// In seq order.
    async fn unembedded(&self, lease: &LeaseToken, limit: u32) -> Result<Vec<PendingEmbedding>>;
    async fn save_embeddings(&self, lease: &LeaseToken, model: &str, rows: Vec<(ChunkId, Vec<f32>)>) -> Result<()>;
    /// Source `ready` and job `done`, together. No chunks, or any without an embedding: `Conflict`.
    async fn publish(&self, lease: &LeaseToken) -> Result<()>;
    /// Source `failed` and job `failed`, together. `reason` is shown to the student.
    async fn fail(&self, lease: &LeaseToken, reason: &str) -> Result<()>;
}

// ======== processing

/// Implemented by `chunking`; consumed by `ingest`. Pure.
#[cfg_attr(feature = "mocks", mockall::automock)]
pub trait Chunker: Send + Sync {
    /// Chunks every segment with non-blank text, `Text` and `Flagged` alike. Seq is dense from 0.
    fn chunk(&self, segments: &[Segment]) -> Vec<NewChunk>;
}

/// Implemented by `clients`; consumed by `ingest`. Times out after `PARSER_CLIENT_TIMEOUT`.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait Parser: Send + Sync {
    /// Unreadable or over a limit: `Invalid`, permanent. Child crashed: `Upstream { Parser }`,
    /// which `ingest` retries once and then fails. Down or overloaded: `Unavailable(Parser)`.
    async fn parse(&self, media_type: &str, file: Bytes) -> Result<ParsedDocument>;
}

/// Implemented by `clients`; consumed by `ingest` and `retrieval`. Adds the model's prefixes and
/// truncates to `EMBED_CONTEXT_TOKENS` itself. Never returns a zero or non-finite vector: that
/// is `Upstream { Embedder }`.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait Embedder: Send + Sync {
    /// Same length and order as the input.
    async fn documents(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
    async fn query(&self, text: &str) -> Result<Vec<f32>>;
}

/// Implemented by `clients` (over HTTP) and by `gateway` (the real thing); consumed by `answer`
/// and the grounding kernel. Errors: see docs/contracts.md, "Model errors".
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait ChatModel: Send + Sync {
    async fn chat(&self, caller: &ModelCaller, request: ChatRequest) -> Result<ChatResponse>;
}

/// Implemented by `retrieval`; consumed by `answer` and `evals`.
///
/// Runs keyword and vector search concurrently. Only an embedder error degrades to keyword
/// only; any other error is returned. Embedder failed and no keyword hit:
/// `Err(Unavailable(Embedder))`, never `BelowGate`. Over budget, neighbours are dropped before
/// primaries, lowest ranked first.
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

/// Implemented by `grounding`; consumed by `answer`. Drafts, then runs the kernel
/// (`grounding::Checked`): verify, repair once, finish.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait Grounder: Send + Sync {
    /// `question` is verbatim: the only source of given values, and what the answer is bound
    /// to. `standalone` is the follow-up rewritten to resolve references, used for drafting
    /// only. Prior answers are never passed: history is not evidence.
    async fn ground(
        &self,
        caller: &ModelCaller,
        question: &str,
        standalone: &str,
        evidence: &Evidence,
        progress: std::sync::Arc<dyn ProgressSink>,
    ) -> Result<VerifiedAnswer>;
}

/// Implemented by `answer`; consumed by `api-chat`.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait Answerer: Send + Sync {
    /// Returns only after saving; on error nothing is saved. Dropping the future abandons the
    /// answer: nothing is saved and in-flight model calls are cancelled.
    ///
    /// No selected file ready: `Conflict("None of the selected files are ready yet.")`.
    /// Question too long for the endpoint's context: `Invalid`. Endpoint deleted:
    /// `NotFound` before any work, `Conflict("That model was removed. Choose another.")` after.
    async fn answer(
        &self,
        session: &SessionToken,
        request: AskRequest,
        progress: std::sync::Arc<dyn ProgressSink>,
    ) -> Result<MessageView>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobRun {
    Finished,
    /// A dependency is offline. `reason` is for logs.
    Waiting {
        reason: String,
    },
}

/// Implemented by `ingest`; consumed by `worker`.
///
/// The worker: `Finished` ends; `Waiting` and `Err(Unavailable(_))` release as `Waiting`;
/// `Err(LeaseLost)` stops without writing; any other error or a panic releases as `Failed`.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait JobHandler: Send + Sync {
    /// Handles permanent failures itself, through `IngestStore::fail`.
    async fn run(&self, lease: &LeaseToken) -> Result<JobRun>;
}

// ======== gateway

/// Implemented by `store-endpoints`; consumed by `gateway`.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait EndpointStore: Send + Sync {
    /// For building a key binding before insert. Data, not authority.
    async fn user_id(&self, session: &SessionToken) -> Result<UserId>;
    /// Oldest first, then id.
    async fn list_endpoints(&self, session: &SessionToken) -> Result<Vec<EndpointRecord>>;
    async fn endpoint(&self, session: &SessionToken, id: EndpointId) -> Result<EndpointRecord>;
    /// The one endpoint pinned to the job. None pinned or deleted: `NotFound`. Dead lease: `LeaseLost`.
    async fn leased_endpoint(&self, lease: &LeaseToken) -> Result<EndpointRecord>;
    /// Returns the stored record, with its revision.
    async fn insert_endpoint(&self, session: &SessionToken, record: EndpointRecord) -> Result<EndpointRecord>;
    /// Only if the stored revision equals `record.revision`; otherwise
    /// `Conflict("This model was changed elsewhere. Reload and try again.")`.
    async fn update_endpoint(&self, session: &SessionToken, record: EndpointRecord) -> Result<EndpointRecord>;
    /// After a probe: only if the revision is unchanged, else the same `Conflict`.
    async fn update_capabilities(
        &self,
        session: &SessionToken,
        id: EndpointId,
        revision: u32,
        capabilities: Capabilities,
    ) -> Result<EndpointRecord>;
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

#[derive(Clone, PartialEq, Eq)]
pub struct OutboundRequest {
    pub url: String,
    pub grants: Vec<PrivateGrant>,
    pub bearer: Option<ApiKey>,
    pub body: Bytes,
    pub timeout: Duration,
}

impl std::fmt::Debug for OutboundRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "OutboundRequest({} bytes, {:?})", self.body.len(), self.timeout)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct OutboundResponse {
    pub status: u16,
    pub body: Bytes,
}

impl std::fmt::Debug for OutboundResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "OutboundResponse({}, {} bytes)", self.status, self.body.len())
    }
}

/// Implemented by `netguard`; consumed by `openai` and `gateway`. The only way out to a model.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait Outbound: Send + Sync {
    /// Policy check without sending. Used when an endpoint is saved. Refused: `Forbidden`.
    async fn check(&self, url: &str, grants: &[PrivateGrant]) -> Result<()>;
    /// Re-checks, pins the address, refuses redirects, ignores proxy variables, caps the
    /// response at 8 MB. Connect failure or timeout: `Unavailable(ChatModel)`.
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

/// Implemented by `openai`; consumed by `gateway`. Makes exactly one upstream call per `chat`
/// (no retries), and maps statuses as docs/contracts.md "Model errors" says.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait Upstream: Send + Sync {
    async fn chat(&self, target: &UpstreamTarget, request: ChatRequest) -> Result<ChatResponse>;
    /// Synthetic input only. An error means plain chat does not work.
    async fn probe(&self, target: &UpstreamTarget) -> Result<Capabilities>;
}
