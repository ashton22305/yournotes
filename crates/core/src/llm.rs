//! The OpenAI-compatible shapes we speak: chat through the gateway, and embeddings.

use crate::error::{Dependency, Error, Result};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::time::Duration;

/// What the gateway says of a call that failed, where the caller acts on which way it did. A
/// refusal of the request or an unusable reply is about this request; a call that timed out was
/// sent and may be paid for.
pub const REFUSED: &str = "The model refused the request.";
pub const UNREADABLE_REPLY: &str = "The model's reply couldn't be read.";
pub const REPLY_TOO_LARGE: &str = "The model's reply was too large.";
pub const TIMED_OUT: &str = "The model took too long to answer. Try again shortly.";
/// What it says of a job's call that was dropped, or not yet made, so that others go first.
pub const GAVE_WAY: &str = "The model is answering something else first.";

#[derive(Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
    /// Pictures that go with the text, for a model that reads images.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<Image>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Image {
    /// Said before the picture, so the text can name it.
    pub label: String,
    pub media_type: String,
    /// The file, in base64.
    pub data: String,
}

impl ChatMessage {
    pub fn new(role: &str, content: impl Into<String>) -> Self {
        Self { role: role.into(), content: content.into(), images: vec![] }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ChatRequest {
    pub messages: Vec<ChatMessage>,
    pub max_tokens: u32,
    pub temperature: f32,
    /// A JSON schema the reply should follow.
    #[serde(default)]
    pub schema: Option<serde_json::Value>,
}

impl ChatRequest {
    pub fn new(system: &str, user: String, max_tokens: u32, schema: Option<serde_json::Value>) -> Self {
        Self {
            messages: vec![ChatMessage::new("system", system), ChatMessage::new("user", user)],
            max_tokens,
            temperature: 0.0,
            schema,
        }
    }

    /// The pictures go with what the user says.
    pub fn with_images(mut self, images: Vec<Image>) -> Self {
        if let Some(last) = self.messages.last_mut() {
            last.images = images;
        }
        self
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ChatReply {
    pub content: String,
    pub truncated: bool,
}

pub trait Chat: Sync {
    fn chat(&self, request: ChatRequest) -> impl Future<Output = Result<ChatReply>> + Send;
}

/// Models without schema support sometimes wrap JSON in a code fence.
pub fn parse_reply<T: serde::de::DeserializeOwned>(reply: &ChatReply) -> Option<T> {
    if reply.truncated {
        return None;
    }
    let text = reply.content.trim();
    let text = text
        .strip_prefix("```")
        .and_then(|t| t.strip_suffix("```"))
        .map(|t| t.trim_start_matches("json").trim())
        .unwrap_or(text);
    serde_json::from_str(text).ok()
}

/// Errs high, since every model tokenizes differently.
pub fn estimate_tokens(text: &str) -> usize {
    let ascii = text.bytes().filter(u8::is_ascii).count();
    ascii.div_ceil(3) + (text.len() - ascii)
}

/// The embedding service, as the services use it. `Embedder` is the real one;
/// `testkit::FakeEmbeddings` stands in for it in tests.
pub trait Embeddings: Send + Sync {
    /// The name of the embedding model, which is saved with every vector.
    fn model(&self) -> &str;

    /// One vector per input, all the same size, whatever size the model uses.
    fn embed(&self, inputs: &[String], timeout: Duration) -> impl Future<Output = Result<Vec<Vec<f32>>>> + Send;
}

#[derive(Clone)]
pub struct Embedder {
    http: reqwest::Client,
    url: String,
    key: Option<String>,
    pub model: String,
}

impl Embedder {
    /// `url` is the base URL; `/embeddings` is added.
    pub fn new(url: &str, key: Option<String>, model: &str) -> Self {
        Self {
            http: reqwest::Client::new(),
            url: format!("{}/embeddings", url.trim_end_matches('/')),
            key,
            model: model.into(),
        }
    }

    pub fn from_env() -> Result<Self> {
        let key = crate::config::env_opt("EMBEDDING_KEY")?;
        Ok(Self::new(&crate::config::env("EMBEDDING_URL")?, key, &crate::config::env("EMBEDDING_MODEL")?))
    }

    async fn send(&self, inputs: &[String], timeout: Duration) -> Result<reqwest::Response> {
        let started = std::time::Instant::now();
        let body = serde_json::json!({"model": self.model, "input": inputs});
        let mut request = self.http.post(&self.url).timeout(timeout).json(&body);
        if let Some(key) = &self.key {
            request = request.bearer_auth(key);
        }
        let response = request.send().await.map_err(|_| down())?;
        let status = response.status();
        let took = started.elapsed().as_millis() as u64;
        crate::log::info(
            "embedding_call",
            serde_json::json!({"status": status.as_u16(), "inputs": inputs.len(), "duration_ms": took}),
        );
        if status.is_server_error() || status.as_u16() == 429 {
            return Err(down());
        }
        status.is_success().then_some(response).ok_or_else(unusable)
    }
}

impl Embeddings for Embedder {
    fn model(&self) -> &str {
        &self.model
    }

    async fn embed(&self, inputs: &[String], timeout: Duration) -> Result<Vec<Vec<f32>>> {
        let response = self.send(inputs, timeout).await?;
        let mut reply: Reply = response.json().await.map_err(|_| unusable())?;
        reply.data.sort_by_key(|item| item.index);
        if !well_formed(&reply.data, inputs.len()) {
            return Err(unusable());
        }
        Ok(reply.data.into_iter().map(|i| i.embedding).collect())
    }
}

#[derive(Deserialize)]
struct Item {
    index: usize,
    embedding: Vec<f32>,
}

#[derive(Deserialize)]
struct Reply {
    data: Vec<Item>,
}

fn down() -> Error {
    Error::unavailable(Dependency::Embedder)
}

fn unusable() -> Error {
    Error::upstream(Dependency::Embedder, "Search isn't set up correctly on this site.")
}

/// One vector per input, in order, all the same non-zero size and all finite numbers.
fn well_formed(items: &[Item], inputs: usize) -> bool {
    let size = items.first().map_or(0, |i| i.embedding.len());
    let sound =
        |(n, i): (usize, &Item)| i.index == n && i.embedding.len() == size && i.embedding.iter().all(|x| x.is_finite());
    items.len() == inputs && size > 0 && items.iter().enumerate().all(sound)
}

/// pgvector's text form.
pub fn vector_text(v: &[f32]) -> String {
    let parts: Vec<String> = v.iter().map(f32::to_string).collect();
    format!("[{}]", parts.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Code;

    fn reply(content: &str, truncated: bool) -> ChatReply {
        ChatReply { content: content.into(), truncated }
    }

    fn parsed(r: &ChatReply) -> Option<serde_json::Value> {
        parse_reply(r)
    }

    #[test]
    fn json_is_read_with_or_without_a_code_fence_and_never_when_cut_short() {
        let want = Some(serde_json::json!({"a": 1}));
        assert_eq!(parsed(&reply("{\"a\": 1}", false)), want);
        assert_eq!(parsed(&reply("```json\n{\"a\": 1}\n```", false)), want);
        assert_eq!(parsed(&reply("```\n{\"a\": 1}\n```", false)), want);
        assert_eq!(parsed(&reply("{\"a\": 1}", true)), None);
        assert_eq!(parsed(&reply("not json", false)), None);
    }

    #[test]
    fn the_two_ways_the_embedder_fails_are_told_apart() {
        assert_eq!(down().code, Code::Unavailable);
        assert_eq!(unusable().code, Code::Upstream);
    }

    #[test]
    fn the_embedder_needs_its_address_and_model() {
        if std::env::var("EMBEDDING_URL").is_err() {
            assert!(Embedder::from_env().is_err());
        }
    }
}

#[cfg(test)]
mod embedder {
    use super::*;
    use crate::error::Code;
    use crate::testkit::server::recording;
    use axum::http::StatusCode;

    /// The reply to two inputs from a service that answers with `status` and `body`.
    async fn embedded(status: StatusCode, body: &'static str) -> Result<Vec<Vec<f32>>> {
        let (at, _) = recording(move |_| (status, body.to_owned())).await;
        let embedder = Embedder::new(&at, None, "m");
        embedder.embed(&["a".to_owned(), "b".to_owned()], Duration::from_secs(5)).await
    }

    #[tokio::test]
    async fn the_inputs_go_with_the_model_and_key_and_the_vectors_come_back_in_order() {
        let body = r#"{"data":[{"index":1,"embedding":[2.0]},{"index":0,"embedding":[1.0]}]}"#;
        let (at, log) = recording(move |_| (StatusCode::OK, body.to_owned())).await;
        let embedder = Embedder::new(&format!("{at}/v1/"), Some("key".into()), "m");
        assert_eq!(Embeddings::model(&embedder), "m");
        let inputs = ["a".to_owned(), "b".to_owned()];
        assert_eq!(embedder.embed(&inputs, Duration::from_secs(5)).await.unwrap(), [[1.0], [2.0]]);
        let sent = log.lock().unwrap().clone();
        assert_eq!((sent[0].uri.as_str(), sent[0].header("authorization")), ("/v1/embeddings", Some("Bearer key")));
        let asked: serde_json::Value = serde_json::from_str(&sent[0].body).unwrap();
        assert_eq!(asked, serde_json::json!({"model": "m", "input": ["a", "b"]}));
    }

    #[tokio::test]
    async fn a_busy_service_is_unavailable_and_an_unusable_reply_is_upstream() {
        for status in [StatusCode::TOO_MANY_REQUESTS, StatusCode::BAD_GATEWAY] {
            assert_eq!(embedded(status, "").await.unwrap_err().code, Code::Unavailable);
        }
        assert_eq!(embedded(StatusCode::UNAUTHORIZED, "").await.unwrap_err().code, Code::Upstream);
        for body in ["not json", r#"{"data":[{"index":0,"embedding":[1.0]}]}"#] {
            assert_eq!(embedded(StatusCode::OK, body).await.unwrap_err().code, Code::Upstream);
        }
    }
}
