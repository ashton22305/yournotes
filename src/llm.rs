//! The OpenAI-compatible shapes we speak: chat through the gateway, and embeddings.

use crate::error::{Dependency, Error, Result};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::time::Duration;

/// What the gateway says of a call that was sent and got no whole answer in time, and so may be
/// paid for. The code stays `unavailable`; a caller that acts on the difference compares this.
pub const TIMED_OUT: &str = "The model took too long to answer. Try again shortly.";

#[derive(Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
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
            messages: vec![
                ChatMessage { role: "system".into(), content: system.into() },
                ChatMessage { role: "user".into(), content: user },
            ],
            max_tokens,
            temperature: 0.0,
            schema,
        }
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

    /// One vector per input, all the same size, whatever size the model uses.
    pub async fn embed(&self, inputs: &[String], timeout: Duration) -> Result<Vec<Vec<f32>>> {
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
