//! The OpenAI-compatible shapes we speak: chat through the gateway, and embeddings.

use crate::error::{Dependency, Error, Result};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::time::Duration;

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

    pub fn from_env() -> Self {
        Self::new(
            &crate::config::env("EMBEDDING_URL"),
            crate::config::env_opt("EMBEDDING_KEY"),
            &crate::config::env("EMBEDDING_MODEL"),
        )
    }

    /// One vector per input, all the same size, whatever size the model uses.
    pub async fn embed(&self, inputs: &[String], timeout: Duration) -> Result<Vec<Vec<f32>>> {
        #[derive(Deserialize)]
        struct Item {
            index: usize,
            embedding: Vec<f32>,
        }
        #[derive(Deserialize)]
        struct Reply {
            data: Vec<Item>,
        }
        let down = || Error::unavailable(Dependency::Embedder);
        let unusable =
            || Error::upstream(Dependency::Embedder, "Search isn't set up correctly on this site.");
        let started = std::time::Instant::now();
        let mut request = self
            .http
            .post(&self.url)
            .timeout(timeout)
            .json(&serde_json::json!({"model": self.model, "input": inputs}));
        if let Some(key) = &self.key {
            request = request.bearer_auth(key);
        }
        let response = request.send().await.map_err(|_| down())?;
        let status = response.status();
        crate::log::info(
            "embedding_call",
            serde_json::json!({"status": status.as_u16(), "inputs": inputs.len(),
                "duration_ms": started.elapsed().as_millis() as u64}),
        );
        if status.is_server_error() || status.as_u16() == 429 {
            return Err(down());
        }
        if !status.is_success() {
            return Err(unusable());
        }
        let mut reply: Reply = response.json().await.map_err(|_| unusable())?;
        reply.data.sort_by_key(|item| item.index);
        let size = reply.data.first().map_or(0, |i| i.embedding.len());
        let ok = reply.data.len() == inputs.len()
            && size > 0
            && reply.data.iter().enumerate().all(|(n, i)| {
                i.index == n && i.embedding.len() == size && i.embedding.iter().all(|x| x.is_finite())
            });
        if !ok {
            return Err(unusable());
        }
        Ok(reply.data.into_iter().map(|i| i.embedding).collect())
    }
}

/// pgvector's text form.
pub fn vector_text(v: &[f32]) -> String {
    let parts: Vec<String> = v.iter().map(f32::to_string).collect();
    format!("[{}]", parts.join(","))
}
