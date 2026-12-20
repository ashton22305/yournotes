//! What the parser returns, and how the worker asks for it.

use crate::error::{Code, Dependency, Error, Result};
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Serialize, Deserialize)]
pub struct Page {
    pub text: String,
    /// The page may hold more than its text: little text, unreadable characters or large images.
    pub flagged: bool,
}

#[derive(Serialize, Deserialize)]
pub struct Parsed {
    pub producer: String,
    pub pages: Vec<Page>,
}

pub async fn parse(http: &reqwest::Client, url: &str, file: Vec<u8>, timeout: Duration) -> Result<Parsed> {
    let down = || Error::unavailable(Dependency::Parser);
    let response = http
        .post(format!("{}/parse", url.trim_end_matches('/')))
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
        parse(&http, url, vec![1], Duration::from_millis(300)).await.err().expect("an error")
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
}
