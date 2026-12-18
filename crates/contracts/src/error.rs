use serde::{Deserialize, Serialize};

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dependency {
    Database,
    ChatModel,
    Embedder,
    Parser,
    Gateway,
}

/// The only error that crosses a port. Which variant each situation gets is in docs/contracts.md.
///
/// A row owned by someone else is `NotFound`, exactly like one that does not exist.
/// A failure is never turned into "not in your material".
/// `Unauthenticated` (401) only ever means "no live session": a wrong password is `Invalid`.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Missing, forged, expired or revoked credential.
    #[error("not signed in")]
    Unauthenticated,
    /// Known caller, disallowed action: wrong Origin, or an ungranted private address.
    #[error("{0}")]
    Forbidden(String),
    #[error("not found")]
    NotFound,
    /// The message is shown to the user.
    #[error("{0}")]
    Conflict(String),
    /// The message is shown to the user.
    #[error("{0}")]
    Invalid(String),
    /// A file or request body over its limit.
    #[error("too large")]
    TooLarge,
    #[error("too many attempts")]
    RateLimited,
    /// The worker no longer owns the job. Stop without writing anything.
    #[error("lease lost")]
    LeaseLost,
    /// Temporarily unreachable, timed out or overloaded. Retryable.
    #[error("{0:?} is unavailable")]
    Unavailable(Dependency),
    /// Answered, but unusably: bad key, unknown model, malformed output.
    /// The message is safe to show and never echoes an upstream body.
    #[error("{message}")]
    Upstream { dependency: Dependency, message: String },
    /// Every claim of an answer failed checking. Retryable; nothing is saved.
    #[error("Couldn't produce an answer I could verify.")]
    Unverified,
    /// For logs only. Must not contain document text, tokens or keys.
    #[error("internal error")]
    Internal(String),
}

/// JSON body of every non-2xx response, public or internal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub code: String,
    pub message: String,
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dependency: Option<Dependency>,
}

impl Error {
    pub fn status(&self) -> u16 {
        match self {
            Self::Unauthenticated => 401,
            Self::Forbidden(_) => 403,
            Self::NotFound => 404,
            Self::Conflict(_) | Self::LeaseLost => 409,
            Self::TooLarge => 413,
            Self::Invalid(_) => 422,
            Self::RateLimited => 429,
            Self::Internal(_) => 500,
            Self::Upstream { .. } | Self::Unverified => 502,
            Self::Unavailable(_) => 503,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Unauthenticated => "unauthenticated",
            Self::Forbidden(_) => "forbidden",
            Self::NotFound => "not_found",
            Self::Conflict(_) => "conflict",
            Self::LeaseLost => "lease_lost",
            Self::TooLarge => "too_large",
            Self::Invalid(_) => "invalid",
            Self::RateLimited => "rate_limited",
            Self::Internal(_) => "internal",
            Self::Upstream { .. } => "upstream",
            Self::Unverified => "unverified",
            Self::Unavailable(_) => "unavailable",
        }
    }

    pub fn retryable(&self) -> bool {
        matches!(self, Self::RateLimited | Self::Unavailable(_) | Self::Unverified)
    }

    pub fn body(&self) -> ErrorBody {
        let dependency = match self {
            Self::Unavailable(d) | Self::Upstream { dependency: d, .. } => Some(*d),
            _ => None,
        };
        let message = match self {
            Self::Unauthenticated => "Sign in to continue.".into(),
            Self::NotFound => "That doesn't exist.".into(),
            Self::TooLarge => "That's larger than yournotes accepts.".into(),
            Self::LeaseLost => "The job was taken over by another worker.".into(),
            Self::RateLimited => "Too many attempts. Wait a minute and try again.".into(),
            Self::Internal(_) => "Something went wrong.".into(),
            Self::Unavailable(Dependency::ChatModel) => "Your model isn't responding.".into(),
            Self::Unavailable(_) => "Part of yournotes isn't responding. Try again shortly.".into(),
            other => other.to_string(),
        };
        ErrorBody {
            code: self.code().into(),
            message,
            retryable: self.retryable(),
            dependency,
        }
    }

    /// Inverse of [`Error::body`], for HTTP clients of internal services. A body that does not
    /// decode as a known error is `Internal`, and its text is never kept.
    pub fn from_body(body: ErrorBody) -> Self {
        let message = body.message;
        match (body.code.as_str(), body.dependency) {
            ("unauthenticated", _) => Self::Unauthenticated,
            ("forbidden", _) => Self::Forbidden(message),
            ("not_found", _) => Self::NotFound,
            ("conflict", _) => Self::Conflict(message),
            ("lease_lost", _) => Self::LeaseLost,
            ("too_large", _) => Self::TooLarge,
            ("invalid", _) => Self::Invalid(message),
            ("rate_limited", _) => Self::RateLimited,
            ("unverified", _) => Self::Unverified,
            ("unavailable", d) => Self::Unavailable(d.unwrap_or(Dependency::Gateway)),
            ("upstream", Some(dependency)) => Self::Upstream { dependency, message },
            ("internal", _) => Self::Internal("an internal service failed".into()),
            _ => Self::Internal("unrecognised error from an internal service".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_round_trips() {
        for e in [
            Error::Unauthenticated,
            Error::Forbidden("no".into()),
            Error::NotFound,
            Error::Conflict("dup".into()),
            Error::Invalid("bad".into()),
            Error::TooLarge,
            Error::RateLimited,
            Error::LeaseLost,
            Error::Unavailable(Dependency::Parser),
            Error::Upstream {
                dependency: Dependency::ChatModel,
                message: "key rejected".into(),
            },
            Error::Unverified,
        ] {
            assert_eq!(Error::from_body(e.body()), e);
        }
    }

    #[test]
    fn internal_detail_is_not_public() {
        assert!(!Error::Internal("column x".into()).body().message.contains("column"));
        let echoed = ErrorBody {
            code: "weird".into(),
            message: "DOCUMENT TEXT sk-SECRET".into(),
            retryable: false,
            dependency: None,
        };
        assert!(!format!("{:?}", Error::from_body(echoed)).contains("SECRET"));
        let bare = ErrorBody {
            code: "unavailable".into(),
            message: String::new(),
            retryable: true,
            dependency: None,
        };
        assert!(Error::from_body(bare).retryable());
    }

    #[test]
    fn only_a_missing_session_is_401() {
        for e in [
            Error::Invalid("Wrong username or password.".into()),
            Error::LeaseLost,
            Error::Forbidden("x".into()),
        ] {
            assert_ne!(e.status(), 401);
        }
        assert_eq!(Error::Unauthenticated.status(), 401);
    }
}
