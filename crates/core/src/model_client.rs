//! The gateway's internal calls, as the api makes them with a person's session and the worker with
//! a job's lease. The gateway decides from that which model it is and whose limits apply.

use crate::caller::LEASE_HEADER;
use crate::error::{Dependency, Error, Result};
use crate::llm::{Chat, ChatReply, ChatRequest};
use crate::web::{REQUEST_ID_HEADER, SESSION_COOKIE};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::time::Duration;

/// What is known about the model before calling it.
#[derive(Clone, Serialize, Deserialize)]
pub struct ModelInfo {
    pub context_size: usize,
    /// Whether it reads images.
    pub vision: bool,
}

/// The model one caller reaches: `chat`, and what is known about it.
pub trait Model: Chat + Send {
    fn info(&self) -> impl Future<Output = Result<ModelInfo>> + Send;
}

/// The gateway, as the api and worker use it: the model for a person's session or a job's lease.
/// `GatewayClient` is the real one; `testkit::FakeGateway` stands in for it in tests.
pub trait ModelGateway: Send + Sync {
    type Model: Model + 'static;

    /// For a person waiting on the answer: whoever waits bounds the time.
    fn for_session(&self, session: &str) -> Self::Model;

    fn for_job(&self, lease: &str, timeout: Duration) -> Self::Model;
}

/// Where the gateway's internal listener is.
#[derive(Clone)]
pub struct GatewayClient {
    pub http: reqwest::Client,
    pub url: String,
}

impl ModelGateway for GatewayClient {
    type Model = GatewayModel;

    fn for_session(&self, session: &str) -> GatewayModel {
        GatewayModel::for_session(self.http.clone(), &self.url, session)
    }

    fn for_job(&self, lease: &str, timeout: Duration) -> GatewayModel {
        GatewayModel::for_job(self.http.clone(), &self.url, lease, timeout)
    }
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
}

impl Model for GatewayModel {
    async fn info(&self) -> Result<ModelInfo> {
        self.send(self.http.get(format!("{}/internal/model", self.url))).await
    }
}

impl Chat for GatewayModel {
    async fn chat(&self, request: ChatRequest) -> Result<ChatReply> {
        self.send(self.http.post(format!("{}/internal/chat", self.url)).json(&request)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Code;
    use crate::testkit::server::{Log, recording};
    use axum::http::StatusCode;

    async fn gateway(status: StatusCode, body: &'static str) -> (GatewayClient, Log) {
        let (url, log) = recording(move |_| (status, body.to_owned())).await;
        (GatewayClient { http: reqwest::Client::new(), url }, log)
    }

    #[tokio::test]
    async fn a_person_is_known_by_the_session_cookie_and_a_job_by_its_lease() {
        let (client, log) = gateway(StatusCode::OK, r#"{"context_size":9,"vision":true}"#).await;
        let info = client.for_session("s1").info().await.unwrap();
        assert_eq!((info.context_size, info.vision), (9, true));
        client.for_job("l1", Duration::from_secs(5)).info().await.unwrap();
        let sent = log.lock().unwrap().clone();
        assert_eq!(sent[0].uri, "/internal/model");
        assert_eq!(sent[0].header("cookie").unwrap(), format!("{SESSION_COOKIE}=s1"));
        assert_eq!((sent[0].header(LEASE_HEADER), sent[1].header(LEASE_HEADER)), (None, Some("l1")));
        assert!(sent[1].header(REQUEST_ID_HEADER).is_some());
    }

    #[tokio::test]
    async fn a_chat_is_posted_and_the_gateways_refusal_is_passed_on() {
        let (client, log) = gateway(StatusCode::OK, r#"{"content":"hi","truncated":false}"#).await;
        let ask = || ChatRequest::new("s", "u".into(), 1, None);
        assert_eq!(client.for_session("s").chat(ask()).await.unwrap().content, "hi");
        let sent = log.lock().unwrap().clone();
        assert_eq!((sent[0].method.as_str(), sent[0].uri.as_str()), ("POST", "/internal/chat"));

        let refusal = r#"{"code":"rate_limited","message":"Later."}"#;
        let (client, _) = gateway(StatusCode::TOO_MANY_REQUESTS, refusal).await;
        assert_eq!(client.for_session("s").chat(ask()).await.err().unwrap().code, Code::RateLimited);
        for (status, body) in [(StatusCode::OK, "not json"), (StatusCode::BAD_GATEWAY, "not json")] {
            let (client, _) = gateway(status, body).await;
            assert_eq!(client.for_session("s").info().await.err().unwrap().code, Code::Unavailable);
        }
    }
}
