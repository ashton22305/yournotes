//! What the parser returns, and how the worker asks for it.

use crate::error::{Code, Dependency, Error, Result};
use crate::location::Unit;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::time::Duration;

#[derive(Serialize, Deserialize)]
pub struct Parsed {
    pub producer: String,
    pub units: Vec<Unit>,
    /// What the content turned out to be, where that can differ from what the name said.
    #[serde(default)]
    pub media_type: Option<String>,
    /// The pictures of units that may hold more than their text, to be read by a model.
    #[serde(default)]
    pub pictures: Vec<Picture>,
}

#[derive(Serialize, Deserialize)]
pub struct Picture {
    /// The unit it is of, counted from 1.
    pub unit: u32,
    pub media_type: String,
    /// The file, in base64.
    pub data: String,
}

/// The parser, as the worker uses it. `ParserClient` is the real one; `testkit::FakeParser` stands
/// in for it in tests.
pub trait Parse: Send + Sync {
    fn parse(&self, media_type: &str, file: Vec<u8>, timeout: Duration) -> impl Future<Output = Result<Parsed>> + Send;
}

/// Where the parser is.
#[derive(Clone)]
pub struct ParserClient {
    pub http: reqwest::Client,
    pub url: String,
}

impl Parse for ParserClient {
    async fn parse(&self, media_type: &str, file: Vec<u8>, timeout: Duration) -> Result<Parsed> {
        parse(&self.http, &self.url, media_type, file, timeout).await
    }
}

pub async fn parse(
    http: &reqwest::Client,
    url: &str,
    media_type: &str,
    file: Vec<u8>,
    timeout: Duration,
) -> Result<Parsed> {
    let down = || Error::unavailable(Dependency::Parser);
    let response = http
        .post(format!("{}/parse", url.trim_end_matches('/')))
        .query(&[("type", media_type)])
        .timeout(timeout)
        .header(crate::web::REQUEST_ID_HEADER, crate::log::request_id())
        .body(file)
        .send()
        .await
        // Busy, restarting, slow to answer: the file is not at fault, so the job waits and retries.
        .map_err(|_| down())?;
    if response.status().is_success() {
        return response.json().await.map_err(|_| Error::internal("unreadable parser reply"));
    }
    // An `invalid` reply is the parser saying the file is at fault (damaged, too big, or it
    // crashed the reader): final, not retried. Anything else counts as a failed attempt.
    let error: Error = response.json().await.map_err(|_| Error::internal("the parser failed on a file"))?;
    Err(if error.code == Code::Invalid { error } else { Error::internal("the parser failed on a file") })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use axum::routing::post;
    use axum::{Json, Router};

    async fn parser(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        format!("http://{at}")
    }

    async fn asked(url: &str) -> Error {
        let http = reqwest::Client::new();
        parse(&http, url, "application/pdf", vec![1], Duration::from_millis(300)).await.err().expect("an error")
    }

    #[tokio::test]
    async fn only_the_parser_saying_the_file_is_at_fault_fails_it() {
        // The parser says the file is damaged: final.
        let damaged =
            parser(Router::new().route(
                "/parse",
                post(|| async { (StatusCode::UNPROCESSABLE_ENTITY, Json(Error::invalid("damaged"))) }),
            ))
            .await;
        assert_eq!(asked(&damaged).await.code, Code::Invalid);
        // Slow or busy (a wait for its one slot looks like this): the job waits and retries.
        let slow = parser(Router::new().route(
            "/parse",
            post(|| async {
                tokio::time::sleep(Duration::from_secs(3)).await;
                "late"
            }),
        ))
        .await;
        assert_eq!(asked(&slow).await.code, Code::Unavailable);
        // Down: the same.
        assert_eq!(asked("http://127.0.0.1:1").await.code, Code::Unavailable);
        // A broken parser is a failed attempt, not the file's fault.
        let broken = parser(Router::new().route("/parse", post(|| async { StatusCode::INTERNAL_SERVER_ERROR }))).await;
        assert_eq!(asked(&broken).await.code, Code::Internal);
    }

    #[tokio::test]
    async fn the_client_sends_the_file_under_its_type_and_reads_what_came_of_it() {
        let reply = r#"{"producer":"p","units":[]}"#;
        let (url, log) = crate::testkit::server::recording(move |_| (StatusCode::OK, reply.to_owned())).await;
        let client = ParserClient { http: reqwest::Client::new(), url: format!("{url}/") };
        let parsed = Parse::parse(&client, "text/plain", b"file".to_vec(), Duration::from_secs(5)).await.unwrap();
        assert_eq!(parsed.producer, "p");
        let sent = log.lock().unwrap().clone();
        assert_eq!((sent[0].uri.as_str(), sent[0].body.as_str()), ("/parse?type=text%2Fplain", "file"));
    }
}
