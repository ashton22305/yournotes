//! The one error shape, public and internal (docs/contracts.md).

use axum::Json;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    Unauthenticated,
    Forbidden,
    NotFound,
    Conflict,
    LeaseLost,
    TooLarge,
    Invalid,
    RateLimited,
    Internal,
    Upstream,
    Unverified,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dependency {
    Database,
    ChatModel,
    Embedder,
    Parser,
    Gateway,
    FileStore,
    SignIn,
}

#[derive(Clone, Debug, thiserror::Error, Serialize, Deserialize)]
#[error("{code:?}: {message}")]
pub struct Error {
    pub code: Code,
    /// Written for students. Never text from another service.
    pub message: String,
    #[serde(default)]
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dependency: Option<Dependency>,
    /// When a usage limit frees up (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<String>,
    /// For logs only: never serialized. No document text, tokens or keys.
    #[serde(skip)]
    pub detail: String,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retryable: matches!(code, Code::RateLimited | Code::Unavailable | Code::Unverified),
            dependency: None,
            retry_at: None,
            detail: String::new(),
        }
    }
    pub fn unauthenticated() -> Self {
        Self::new(Code::Unauthenticated, "Sign in to continue.")
    }
    pub fn not_found() -> Self {
        Self::new(Code::NotFound, "That doesn't exist.")
    }
    pub fn forbidden(m: impl Into<String>) -> Self {
        Self::new(Code::Forbidden, m)
    }
    pub fn conflict(m: impl Into<String>) -> Self {
        Self::new(Code::Conflict, m)
    }
    pub fn invalid(m: impl Into<String>) -> Self {
        Self::new(Code::Invalid, m)
    }
    pub fn too_large() -> Self {
        Self::new(Code::TooLarge, "That's larger than yournotes accepts.")
    }
    pub fn lease_lost() -> Self {
        Self::new(Code::LeaseLost, "The job was taken over by another worker.")
    }
    pub fn internal(detail: impl std::fmt::Display) -> Self {
        let mut e = Self::new(Code::Internal, "Something went wrong.");
        e.detail = detail.to_string();
        e
    }
    pub fn unavailable(d: Dependency) -> Self {
        let message = match d {
            Dependency::ChatModel => "The model isn't responding. Try again shortly.",
            _ => "Part of yournotes isn't responding. Try again shortly.",
        };
        let mut e = Self::new(Code::Unavailable, message);
        e.dependency = Some(d);
        e
    }
    /// The whole answer ran past its time limit: no one dependency is to blame.
    pub fn too_slow() -> Self {
        Self::new(Code::Unavailable, "That took too long. Try asking again.")
    }
    /// A dependency answered, but unusably.
    pub fn upstream(d: Dependency, message: impl Into<String>) -> Self {
        let mut e = Self::new(Code::Upstream, message);
        e.dependency = Some(d);
        e
    }

    pub fn status(&self) -> u16 {
        match self.code {
            Code::Unauthenticated => 401,
            Code::Forbidden => 403,
            Code::NotFound => 404,
            Code::Conflict | Code::LeaseLost => 409,
            Code::TooLarge => 413,
            Code::Invalid => 422,
            Code::RateLimited => 429,
            Code::Internal => 500,
            Code::Upstream | Code::Unverified => 502,
            Code::Unavailable => 503,
        }
    }
}

impl IntoResponse for Error {
    #[expect(clippy::expect_used, reason = "every status is a fixed, valid number")]
    fn into_response(self) -> Response {
        let status = axum::http::StatusCode::from_u16(self.status()).expect("a fixed status");
        if !self.detail.is_empty() {
            crate::log::error("request_failed", serde_json::json!({"detail": self.detail}));
        }
        let mut response = (status, Json(&self)).into_response();
        response.extensions_mut().insert(self.code);
        response
    }
}
