//! JSON between services, and request bodies from the browser.
//!
//! Every browser body rejects unknown fields, and `http_kit::Body` rejects anything that is not a
//! JSON object, so a typo is an error rather than a silent default.

use crate::ids::*;
use crate::secret::{InviteToken, Password, ResetToken};
use serde::{Deserialize, Serialize};

// ---- headers set by trusted hops

/// The proxy removes these three from every browser request.
/// Exactly one of session or lease is sent to the gateway's internal listener.
pub const HEADER_SESSION: &str = "x-yn-session";
pub const HEADER_LEASE: &str = "x-yn-lease";
/// Required with a session, rejected with a lease.
pub const HEADER_ENDPOINT: &str = "x-yn-endpoint";
/// The browser's address. The proxy overwrites it on every request; auth trusts only it, and
/// only because auth is reachable through the proxy alone.
pub const HEADER_CLIENT_IP: &str = "x-yn-client-ip";
pub const CHAT_PATH: &str = "/internal/chat";
pub const HEALTH_PATH: &str = "/healthz";

// ---- gateway internal listener: POST /internal/chat

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatRole {
    System,
    User,
    Assistant,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
}

impl std::fmt::Debug for ChatMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ChatMessage({:?}, {} bytes)", self.role, self.content.len())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JsonFormat {
    pub name: String,
    pub schema: serde_json::Value,
}

/// There is deliberately no model, URL, key or user id here: the gateway decides those.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatRequest {
    pub messages: Vec<ChatMessage>,
    pub max_tokens: u32,
    pub temperature: f64,
    /// `openai` sends it as a response format when the endpoint supports schemas, otherwise as
    /// an instruction appended to the last system message. Callers validate the reply either way.
    pub format: Option<JsonFormat>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatResponse {
    /// Reasoning blocks and surrounding code fences already removed by `openai`.
    pub content: String,
    /// The reply hit the token limit. The caller treats it like unparseable output.
    pub truncated: bool,
}

impl std::fmt::Debug for ChatResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ChatResponse({} bytes, truncated: {})",
            self.content.len(),
            self.truncated
        )
    }
}

// ---- parser: POST /parse, body = file bytes, content-type = media type
//
// 200 `ParsedDocument`. Otherwise an `ErrorBody`:
// * 422 `invalid`: not a readable PDF, encrypted, over `MAX_PAGES` or `MAX_TEXT_BYTES`
// * 502 `upstream` with dependency `parser`: the child crashed or hit its time or memory limit
// * 413 `too_large`: over `MAX_FILE_BYTES`
// * 503 `unavailable` with dependency `parser`: overloaded

pub const PARSE_PATH: &str = "/parse";

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParsedPage {
    /// 1-based, consecutive.
    pub number: u32,
    /// `\n` line endings, no NUL, no lone surrogates. pdfium's line-break hyphen markers
    /// (U+0002, U+FFFE) are kept: the grounding kernel reads them as soft hyphens.
    /// Empty when the page has no text layer.
    pub text: String,
    /// 0.0 to 1.0: share of characters pdfium could not map to Unicode.
    pub unreadable_ratio: f64,
    /// 0.0 to 1.0: share of the page area covered by images.
    pub image_ratio: f64,
}

impl std::fmt::Debug for ParsedPage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ParsedPage({}, {} bytes)", self.number, self.text.len())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParsedDocument {
    /// Name and version, stored as `segment.producer`.
    pub producer: String,
    pub pages: Vec<ParsedPage>,
}

/// A page is flagged (DESIGN 11) when either ratio is over this, or it has under
/// `FLAG_MIN_CHARS` non-space characters. `ingest` applies it; flagged text is still indexed.
pub const FLAG_RATIO: f64 = 0.3;
pub const FLAG_MIN_CHARS: usize = 50;

// ---- embedder: llama.cpp, POST /v1/embeddings
//
// OpenAI shape: `{"model": EMBEDDING_MODEL, "input": [...]}` to `{"data": [{"index", "embedding"}]}`.
// A 4xx is `Upstream { Embedder }` (permanent); connect errors, timeouts and 5xx are
// `Unavailable(Embedder)`.

pub const EMBED_PATH: &str = "/v1/embeddings";
pub const EMBED_DOCUMENT_PREFIX: &str = "search_document: ";
pub const EMBED_QUERY_PREFIX: &str = "search_query: ";

#[derive(Clone, Serialize, Deserialize)]
pub struct EmbedRequest {
    pub model: String,
    pub input: Vec<String>,
}

impl std::fmt::Debug for EmbedRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "EmbedRequest({} inputs)", self.input.len())
    }
}

/// Unknown fields (usage, model) are ignored: this is a third-party server.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EmbedResponse {
    pub data: Vec<EmbedItem>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EmbedItem {
    pub index: usize,
    pub embedding: Vec<f32>,
}

// ---- browser request bodies

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptInviteBody {
    pub invite: InviteToken,
    pub login: String,
    pub password: Password,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoginBody {
    pub login: String,
    pub password: Password,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasswordBody {
    pub current: Password,
    pub new: Password,
}

/// The token comes from the reset link's URL fragment.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResetPasswordBody {
    pub token: ResetToken,
    pub password: Password,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NameBody {
    pub name: String,
}

/// `null` means every ready source; an empty list is refused. The field is required, so a typo
/// cannot widen the scope to every file.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewConversationBody {
    #[serde(deserialize_with = "required")]
    pub source_ids: Option<Vec<SourceId>>,
}

/// A field that must be present, though it may be `null`.
fn required<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    Option::deserialize(d)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskBody {
    pub question: String,
    pub endpoint_id: EndpointId,
}

impl std::fmt::Debug for AskBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AskBody({} bytes, {})", self.question.len(), self.endpoint_id)
    }
}

/// SSE event names. On an ask: `progress` carries a `Progress`, then exactly one `result`
/// (`MessageView`) or `error` (`ErrorBody`) ends the stream. On job events: `job` carries a
/// `JobView`, and the stream ends after a final state, or with one `error`.
pub const EVENT_PROGRESS: &str = "progress";
pub const EVENT_RESULT: &str = "result";
pub const EVENT_ERROR: &str = "error";
pub const EVENT_JOB: &str = "job";
