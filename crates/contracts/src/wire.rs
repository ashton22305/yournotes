//! JSON between services and request bodies from the browser.

use crate::ids::*;
use crate::model::Progress;
use crate::secret::{InviteToken, Password};
use serde::{Deserialize, Serialize};

// ---- gateway internal listener: POST /internal/chat

/// Exactly one of these two headers is sent. The proxy strips both from browser requests.
pub const HEADER_SESSION: &str = "x-yn-session";
pub const HEADER_LEASE: &str = "x-yn-lease";
/// Required with a session, rejected with a lease.
pub const HEADER_ENDPOINT: &str = "x-yn-endpoint";
pub const CHAT_PATH: &str = "/internal/chat";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatRole {
    System,
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JsonFormat {
    pub name: String,
    pub schema: serde_json::Value,
}

/// There is deliberately no model, URL, key or user id here: the gateway decides those.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatRequest {
    pub messages: Vec<ChatMessage>,
    pub max_tokens: u32,
    pub temperature: f32,
    /// Without schema support upstream, the gateway turns this into an instruction.
    /// Callers must validate the reply either way.
    pub format: Option<JsonFormat>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatResponse {
    /// Reasoning blocks and surrounding code fences are already removed.
    pub content: String,
    /// The reply hit the token limit.
    pub truncated: bool,
}

// ---- parser: POST /parse, body = file bytes, content-type = media type

pub const PARSE_PATH: &str = "/parse";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ParsedPage {
    /// 1-based.
    pub number: u32,
    /// `\n` line endings, no NUL bytes. Empty when the page has no text layer.
    pub text: String,
    /// 0.0 to 1.0.
    pub unreadable_ratio: f32,
    pub image_ratio: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ParsedDocument {
    /// Name and version, stored as `segment.producer`.
    pub producer: String,
    pub pages: Vec<ParsedPage>,
}

// ---- embedder: llama.cpp, POST /v1/embeddings

pub const EMBED_PATH: &str = "/v1/embeddings";
pub const EMBED_DOCUMENT_PREFIX: &str = "search_document: ";
pub const EMBED_QUERY_PREFIX: &str = "search_query: ";

// ---- browser request bodies

#[derive(Clone, Debug, Deserialize)]
pub struct AcceptInviteBody {
    pub invite: InviteToken,
    pub login: String,
    pub password: Password,
}

#[derive(Clone, Debug, Deserialize)]
pub struct LoginBody {
    pub login: String,
    pub password: Password,
}

#[derive(Clone, Debug, Deserialize)]
pub struct PasswordBody {
    pub current: Password,
    pub new: Password,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NameBody {
    pub name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewConversationBody {
    #[serde(default)]
    pub source_ids: Vec<SourceId>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AskBody {
    pub question: String,
    pub endpoint_id: EndpointId,
}

/// SSE event names. `progress` carries a `Progress`, `result` a `MessageView`, `error` an
/// `ErrorBody`. A stream ends after exactly one `result` or `error`.
pub const EVENT_PROGRESS: &str = "progress";
pub const EVENT_RESULT: &str = "result";
pub const EVENT_ERROR: &str = "error";
pub type ProgressEvent = Progress;
