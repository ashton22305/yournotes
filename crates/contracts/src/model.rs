//! Domain values. Types ending in `View` are exactly what the browser receives.

use crate::ids::*;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

// ---- accounts

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountView {
    pub id: UserId,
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
    /// `Failed` also when the latest job failed or was cancelled before the source was ready.
    pub status: SourceStatus,
    /// Why it failed, in words a student understands.
    pub error: Option<String>,
    /// The latest ingest job.
    pub job_id: Option<JobId>,
    pub pages: u32,
    pub unreadable_pages: u32,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourcePatch {
    pub title: Option<String>,
    /// An empty string clears the label.
    pub label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewSource {
    pub notebook_id: NotebookId,
    pub title: String,
    pub media_type: String,
}

/// `{"page":3}`, `{"slide":12}` or `{"heading":"...","paragraph":8}`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Locator {
    Page { page: u32 },
    Slide { slide: u32 },
    Section { heading: String, paragraph: u32 },
}

// ---- jobs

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
    pub state: JobState,
    pub progress: IngestProgress,
    pub error: Option<String>,
}

/// The `job.payload` of an ingest job.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestPayload {
    pub source_id: SourceId,
}

/// The `job.checkpoint` of an ingest job. `{}` is the default: nothing done yet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IngestProgress {
    pub parsed: bool,
    pub chunks_total: u32,
    pub chunks_embedded: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IngestJob {
    pub job_id: JobId,
    pub source_id: SourceId,
    pub title: String,
    pub media_type: String,
    pub attempts: u32,
    pub progress: IngestProgress,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentMethod {
    Text,
    Vision,
    Unreadable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub seq: u32,
    pub locator: Locator,
    pub method: SegmentMethod,
    pub producer: String,
    pub text: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewChunk {
    pub seq: u32,
    /// A chunk never spans two locators.
    pub locator: Locator,
    pub heading_path: String,
    /// An exact substring of its segment, so quotes can be checked against it.
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingEmbedding {
    pub chunk_id: ChunkId,
    pub source_title: String,
    pub heading_path: String,
    pub text: String,
}

// ---- search

/// Always concrete and non-empty: ready sources in one notebook.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub notebook_id: NotebookId,
    pub source_ids: Vec<SourceId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Passage {
    pub chunk_id: ChunkId,
    pub source_id: SourceId,
    pub source_title: String,
    pub seq: u32,
    pub locator: Locator,
    pub heading_path: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScoredPassage {
    pub passage: Passage,
    /// Keyword: `ts_rank_cd`. Vector: cosine similarity. Higher is better.
    pub score: f32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Retrieval {
    /// Best first, within budget, neighbours included, no duplicates.
    Found {
        passages: Vec<Passage>,
        keyword_only: bool,
    },
    BelowGate,
}

// ---- conversations

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationView {
    pub id: ConversationId,
    pub notebook_id: NotebookId,
    /// Empty means every ready source in the notebook, resolved at each question.
    pub source_ids: Vec<SourceId>,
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
    pub quote: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimView {
    pub id: String,
    pub text: String,
    pub kind: ClaimKind,
    pub steps: Vec<String>,
    pub citations: Vec<CitationView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageView {
    pub id: MessageId,
    pub role: Role,
    /// The question. `None` for the assistant, which only ever has claims.
    pub text: Option<String>,
    pub outcome: Option<Outcome>,
    pub claims: Vec<ClaimView>,
    pub keyword_only: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// Stored in `message.body`. Citations live in their own table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MessageBody {
    Question {
        text: String,
    },
    Answer {
        claims: Vec<StoredClaim>,
        keyword_only: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredClaim {
    pub id: String,
    pub text: String,
    pub kind: ClaimKind,
    pub steps: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskRequest {
    pub conversation_id: ConversationId,
    pub question: String,
    pub endpoint_id: EndpointId,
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Capabilities {
    pub json_schema: bool,
    pub vision: bool,
}

/// There is deliberately no field for the key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointView {
    pub id: EndpointId,
    pub name: String,
    pub base_url: String,
    pub model: String,
    pub context_tokens: u32,
    pub has_key: bool,
    pub capabilities: Capabilities,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct EndpointInput {
    pub name: String,
    pub base_url: String,
    pub model: String,
    pub context_tokens: u32,
    /// On update: `None` keeps the stored key unless `base_url` changed. An empty key removes it.
    pub key: Option<crate::secret::ApiKey>,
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

/// An admin's permission for one user to reach one private address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrivateGrant {
    pub host: String,
    pub port: u16,
}
