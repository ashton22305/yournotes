//! Domain values. Types ending in `View` are exactly what the browser receives.
//!
//! `Debug` on anything that can hold material (document text, questions, answers) prints ids and
//! sizes only: see docs/contracts.md rule 4.

use crate::ids::*;
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;
use time::OffsetDateTime;

// ---- accounts

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountView {
    pub id: UserId,
    /// Always in the form `canon::normalize_login` produces.
    pub login: String,
}

// ---- notebooks and sources

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotebookView {
    pub id: NotebookId,
    pub name: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// An upload still streaming in has no status: it is not a source yet and is never listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceStatus {
    Queued,
    Processing,
    Ready,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceView {
    pub id: SourceId,
    pub notebook_id: NotebookId,
    pub title: String,
    pub label: Option<String>,
    pub media_type: String,
    pub size_bytes: u64,
    pub status: SourceStatus,
    /// Why it failed, in words a student understands. `None` unless `status` is `failed`.
    pub error: Option<String>,
    /// The latest ingest job.
    pub job_id: Option<JobId>,
    /// 0 until parsed.
    pub pages: u32,
    /// Pages whose text may be incomplete (DESIGN 11). Their text is still indexed.
    pub flagged_pages: u32,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// A missing field or `null` leaves the value unchanged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourcePatch {
    #[serde(default)]
    pub title: Option<String>,
    /// An empty string clears the label.
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewSource {
    pub notebook_id: NotebookId,
    /// Already validated by the router (`canon::clean_name`).
    pub title: String,
    pub media_type: String,
}

/// `{"page":3}`, `{"slide":12}` or `{"heading":"...","paragraph":8}`. All numbers are 1-based.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Locator {
    Page { page: NonZeroU32 },
    Slide { slide: NonZeroU32 },
    Section { heading: String, paragraph: NonZeroU32 },
}

// ---- jobs

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    Ingest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobView {
    pub id: JobId,
    pub kind: JobKind,
    pub state: JobState,
    pub progress: IngestProgress,
    /// In words a student understands. `None` unless `failed` or `cancelled`.
    pub error: Option<String>,
}

/// The `job.checkpoint` of an ingest job. `{}` is the default: nothing done yet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct IngestProgress {
    pub parsed: bool,
    pub chunks_total: u32,
    /// Never more than `chunks_total`.
    pub chunks_embedded: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IngestJob {
    pub job_id: JobId,
    pub source_id: SourceId,
    pub title: String,
    pub media_type: String,
    /// Workers that stopped without finishing it, plus failed attempts. At
    /// `limits::MAX_JOB_FAILURES` the database fails the job.
    pub failures: u32,
    /// Times it waited for an offline dependency. Never fails the job.
    pub waits: u32,
    pub progress: IngestProgress,
}

/// How a page's text was produced.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentMethod {
    /// The text layer, complete as far as the parser can tell.
    Text,
    /// The text layer, kept and indexed, but the page may hold more (images, little text).
    Flagged,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Segment {
    pub seq: u32,
    pub locator: Locator,
    pub method: SegmentMethod,
    pub producer: String,
    /// Possibly empty. Never contains NUL.
    pub text: String,
}

impl std::fmt::Debug for Segment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Segment({}, {:?}, {:?}, {} bytes)",
            self.seq,
            self.locator,
            self.method,
            self.text.len()
        )
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct NewChunk {
    /// 0-based, dense, in reading order.
    pub seq: u32,
    /// A chunk never spans two locators.
    pub locator: Locator,
    pub heading_path: String,
    /// An exact substring of its segment's text, starting and ending at a line boundary, so
    /// quotes can be checked against it.
    pub text: String,
}

impl std::fmt::Debug for NewChunk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "NewChunk({}, {:?}, {} bytes)",
            self.seq,
            self.locator,
            self.text.len()
        )
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct PendingEmbedding {
    pub chunk_id: ChunkId,
    pub source_title: String,
    pub heading_path: String,
    pub text: String,
}

impl std::fmt::Debug for PendingEmbedding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PendingEmbedding({}, {} bytes)", self.chunk_id, self.text.len())
    }
}

impl PendingEmbedding {
    /// The text to embed. `Embedder` adds its prefix; `clients` truncates to the embedder's context.
    pub fn embedded_text(&self) -> String {
        let mut out = self.source_title.clone();
        if !self.heading_path.is_empty() {
            out.push_str(" > ");
            out.push_str(&self.heading_path);
        }
        out.push('\n');
        out.push_str(&self.text);
        out
    }
}

// ---- search

/// Always concrete and non-empty: ready sources in one notebook.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub notebook_id: NotebookId,
    pub source_ids: Vec<SourceId>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Passage {
    pub chunk_id: ChunkId,
    pub source_id: SourceId,
    pub source_title: String,
    pub seq: u32,
    pub locator: Locator,
    pub heading_path: String,
    pub text: String,
}

impl std::fmt::Debug for Passage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Passage({}, {} bytes)", self.chunk_id, self.text.len())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScoredPassage {
    pub passage: Passage,
    /// Keyword: `ts_rank_cd`. Vector: cosine similarity in [-1, 1]. Higher is better. Finite.
    pub score: f32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Retrieval {
    /// Never empty. Primaries best first, then their neighbours, no duplicates, within budget.
    Found {
        passages: Vec<Passage>,
        /// The embedder failed and only keyword search ran.
        keyword_only: bool,
    },
    /// Both searches ran and nothing passed the gate. Never returned when the embedder failed.
    BelowGate,
}

// ---- conversations

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationView {
    pub id: ConversationId,
    pub notebook_id: NotebookId,
    /// `None` means every ready source in the notebook, resolved at each question. Never empty.
    pub source_ids: Option<Vec<SourceId>>,
    /// The first question, shortened. `None` until one has been answered.
    pub title: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
}

/// How much of the question the material covers. Independent of whether claims were dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Answered,
    /// The material covers part of the question.
    Partial,
    NotInMaterial,
}

/// Why an answer is "not in your material".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// Retrieval found nothing relevant enough to try.
    BelowGate,
    /// The model read the passages and said they do not answer it.
    ModelDeclined,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimKind {
    Stated,
    /// Shown as "Worked out from your material".
    Derived,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CitationView {
    /// `None` once the source has been deleted.
    pub source_id: Option<SourceId>,
    pub source_title: String,
    pub locator: Locator,
    /// The passage's own words.
    pub quote: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimView {
    pub id: String,
    pub text: String,
    pub kind: ClaimKind,
    pub steps: Vec<String>,
    /// In the order the model cited them.
    pub citations: Vec<CitationView>,
}

/// A selected file that was not ready when the question was answered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedSource {
    /// `None` once the source has been deleted.
    pub source_id: Option<SourceId>,
    pub title: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageView {
    pub id: MessageId,
    pub role: Role,
    /// The verbatim question. `None` for the assistant, which only ever has claims.
    pub text: Option<String>,
    /// `None` for the user.
    pub outcome: Option<Outcome>,
    /// `Some` exactly when the outcome is `not_in_material`.
    pub refusal: Option<Refusal>,
    /// Some claims failed checking and were left out.
    pub incomplete: bool,
    pub skipped_sources: Vec<SkippedSource>,
    pub claims: Vec<ClaimView>,
    pub keyword_only: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

impl std::fmt::Debug for MessageView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "MessageView({}, {:?}, {:?}, {} claims)",
            self.id,
            self.role,
            self.outcome,
            self.claims.len()
        )
    }
}

/// Stored in `message.body`. Citations live in their own table.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum MessageBody {
    Question {
        text: String,
    },
    Answer {
        claims: Vec<StoredClaim>,
        keyword_only: bool,
        refusal: Option<Refusal>,
        incomplete: bool,
        skipped_sources: Vec<SkippedSource>,
    },
}

impl std::fmt::Debug for MessageBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Question { text } => write!(f, "Question({} bytes)", text.len()),
            Self::Answer { claims, .. } => write!(f, "Answer({} claims)", claims.len()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredClaim {
    pub id: String,
    pub text: String,
    pub kind: ClaimKind,
    pub steps: Vec<String>,
}

/// What a question can be answered from right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadyScope {
    pub notebook_id: NotebookId,
    /// Ready sources among the selection. Empty: answer with an error, save nothing.
    pub ready: Vec<SourceId>,
    /// Selected but not ready, named in the answer.
    pub skipped: Vec<SkippedSource>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct AskRequest {
    pub conversation_id: ConversationId,
    /// Verbatim, already validated by the router.
    pub question: String,
    pub endpoint_id: EndpointId,
}

impl std::fmt::Debug for AskRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "AskRequest({}, {} bytes, {})",
            self.conversation_id,
            self.question.len(),
            self.endpoint_id
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Understanding,
    Searching,
    Reading,
    Checking,
    Repairing,
    Saving,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub stage: Stage,
    /// Passages being read, or claims being checked.
    pub count: Option<u32>,
}

// ---- endpoints

/// What an endpoint accepts, found by probing. Every field defaults to false.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Capabilities {
    pub json_schema: bool,
    pub vision: bool,
    /// Send `max_completion_tokens` instead of `max_tokens`.
    pub max_completion_tokens: bool,
    /// Never send `temperature`.
    pub no_temperature: bool,
}

/// There is deliberately no field for the key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointView {
    pub id: EndpointId,
    pub name: String,
    /// As `canon::normalize_base_url` produces it.
    pub base_url: String,
    pub model: String,
    pub context_tokens: u32,
    pub has_key: bool,
    pub capabilities: Capabilities,
    /// Changes on every write. Send it back with a change, so edits made elsewhere are not lost.
    pub revision: u32,
}

/// Create, or a complete replacement on update.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EndpointInput {
    pub name: String,
    pub base_url: String,
    pub model: String,
    pub context_tokens: u32,
    /// Omitted or `null`: keep the stored key, which is refused if `base_url` changed (the key
    /// is never sent to a new address without being entered again). `""`: no key.
    #[serde(default)]
    pub key: Option<crate::secret::ApiKey>,
    /// Required on update: the `revision` the change was made from.
    #[serde(default)]
    pub revision: Option<u32>,
}

impl std::fmt::Debug for EndpointInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EndpointInput")
            .field("model", &self.model)
            .field("context_tokens", &self.context_tokens)
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct SealedKey {
    /// Random nonce followed by ciphertext and tag.
    pub bytes: Vec<u8>,
    pub key_version: i32,
}

impl std::fmt::Debug for SealedKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SealedKey(v{}, [redacted])", self.key_version)
    }
}

/// The associated data a key is sealed with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyBinding {
    pub user_id: UserId,
    pub endpoint_id: EndpointId,
    pub base_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndpointRecord {
    pub id: EndpointId,
    pub user_id: UserId,
    pub name: String,
    pub base_url: String,
    pub model: String,
    pub context_tokens: u32,
    pub capabilities: Capabilities,
    pub key: Option<SealedKey>,
    /// Ignored on insert. On update, the revision this change was made from.
    pub revision: u32,
}

impl EndpointRecord {
    pub fn view(&self) -> EndpointView {
        EndpointView {
            id: self.id,
            name: self.name.clone(),
            base_url: self.base_url.clone(),
            model: self.model.clone(),
            context_tokens: self.context_tokens,
            has_key: self.key.is_some(),
            capabilities: self.capabilities,
            revision: self.revision,
        }
    }

    pub fn binding(&self) -> KeyBinding {
        KeyBinding {
            user_id: self.user_id,
            endpoint_id: self.id,
            base_url: self.base_url.clone(),
        }
    }
}

/// An admin's permission for one user to reach one private address. `host` is in the form
/// `canon::canonical_host` produces; `port` is explicit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrivateGrant {
    pub host: String,
    pub port: u16,
}
