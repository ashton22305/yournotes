//! The gateway's internal calls, as the api makes them with a person's session and the worker with
//! a job's lease. The gateway decides from that which model it is and whose limits apply.

use super::caller::LEASE_HEADER;
use crate::error::{Dependency, Error, Result};
use crate::llm::{Chat, ChatReply, ChatRequest};
use crate::web::{REQUEST_ID_HEADER, SESSION_COOKIE};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// What is known about the model before calling it.
#[derive(Serialize, Deserialize)]
pub struct ModelInfo {
    pub context_size: usize,
    /// Whether it reads images.
    pub vision: bool,
}

pub struct GatewayModel {
    http: reqwest::Client,
    url: String,
    /// The header that says who is asking, and its value.
    credential: (&'static str, String),
    request_id: String,
    timeout: Option<Duration>,
}

impl GatewayModel {
    fn new(http: reqwest::Client, url: &str, credential: (&'static str, String), timeout: Option<Duration>) -> Self {
        Self { http, url: url.to_owned(), credential, request_id: crate::log::request_id(), timeout }
    }

    /// For a person waiting on the answer: whoever waits bounds the time.
    pub fn for_session(http: reqwest::Client, url: &str, session: &str) -> Self {
        Self::new(http, url, ("cookie", format!("{SESSION_COOKIE}={session}")), None)
    }

    pub fn for_job(http: reqwest::Client, url: &str, lease: &str, timeout: Duration) -> Self {
        Self::new(http, url, (LEASE_HEADER, lease.to_owned()), Some(timeout))
    }

    async fn send<T: serde::de::DeserializeOwned>(&self, mut request: reqwest::RequestBuilder) -> Result<T> {
        let down = || Error::unavailable(Dependency::Gateway);
        if let Some(timeout) = self.timeout {
            request = request.timeout(timeout);
        }
        let response = request
            .header(self.credential.0, &self.credential.1)
            .header(REQUEST_ID_HEADER, &self.request_id)
            .send()
            .await
            .map_err(|_| down())?;
        if response.status().is_success() {
            return response.json().await.map_err(|_| down());
        }
        Err(response.json::<Error>().await.unwrap_or_else(|_| down()))
    }

    pub async fn info(&self) -> Result<ModelInfo> {
        self.send(self.http.get(format!("{}/internal/model", self.url))).await
    }
}

impl Chat for GatewayModel {
    async fn chat(&self, request: ChatRequest) -> Result<ChatReply> {
        self.send(self.http.post(format!("{}/internal/chat", self.url)).json(&request)).await
    }
}
