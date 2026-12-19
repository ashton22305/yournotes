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
        .map_err(|e| if e.is_connect() { down() } else { Error::internal("the parser failed on a file") })?;
    if response.status().is_success() {
        return response.json().await.map_err(|_| Error::internal("unreadable parser reply"));
    }
    // `invalid` is about the file and final; anything else counts as a failed attempt.
    let error: Error = response.json().await.map_err(|_| Error::internal("the parser failed on a file"))?;
    Err(if error.code == Code::Invalid { error } else { Error::internal("the parser failed on a file") })
}
