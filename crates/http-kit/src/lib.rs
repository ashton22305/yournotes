//! What every HTTP service shares: error bodies, the session cookie, and the Origin check.

use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{FromRequest, FromRequestParts, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header, request::Parts};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use serde::de::DeserializeOwned;
use yn_contracts::Error;
use yn_contracts::limits::{SESSION_COOKIE, SESSION_TTL};
use yn_contracts::secret::SessionToken;

/// Return `Result<T, ApiError>` from handlers; `?` converts from `yn_contracts::Error`.
#[derive(Debug)]
pub struct ApiError(pub Error);

impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        Self(error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.0.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, Json(self.0.body())).into_response()
    }
}

/// The session cookie. Its presence does not mean it is valid: the database decides.
pub struct Session(pub SessionToken);

pub fn session_token(headers: &HeaderMap) -> Result<SessionToken, Error> {
    let mut found = None;
    for value in headers.get_all(header::COOKIE) {
        for pair in value.to_str().map_err(|_| Error::Unauthenticated)?.split(';') {
            if let Some((name, value)) = pair.trim().split_once('=')
                && name == SESSION_COOKIE
            {
                if found.is_some() || value.is_empty() {
                    return Err(Error::Unauthenticated);
                }
                found = Some(SessionToken::new(value));
            }
        }
    }
    found.ok_or(Error::Unauthenticated)
}

impl<S: Send + Sync> FromRequestParts<S> for Session {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        Ok(Self(session_token(&parts.headers)?))
    }
}

/// `Json`, with rejections in the standard error body.
pub struct Body<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for Body<T> {
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, ApiError> {
        match Json::<T>::from_request(request, state).await {
            Ok(Json(value)) => Ok(Self(value)),
            Err(JsonRejection::BytesRejection(_)) => Err(Error::TooLarge.into()),
            // The rejection text can echo the body, which may hold a password.
            Err(_) => Err(Error::Invalid("The request wasn't valid.".into()).into()),
        }
    }
}

/// `Path`, where a malformed id is a 404 like any unknown id.
pub struct Id<T>(pub T);

impl<T: DeserializeOwned + Send, S: Send + Sync> FromRequestParts<S> for Id<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        axum::extract::Path::<T>::from_request_parts(parts, state)
            .await
            .map(|p| Self(p.0))
            .map_err(|_: PathRejection| Error::NotFound.into())
    }
}

pub fn set_session_cookie(token: &SessionToken) -> HeaderValue {
    cookie(token.expose(), SESSION_TTL.as_secs())
}

pub fn clear_session_cookie() -> HeaderValue {
    cookie("", 0)
}

fn cookie(value: &str, max_age: u64) -> HeaderValue {
    let text = format!("{SESSION_COOKIE}={value}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age={max_age}");
    HeaderValue::from_str(&text).unwrap_or_else(|_| HeaderValue::from_static(""))
}

/// Wrap every browser-facing router: writes need exactly the configured Origin.
pub fn browser_facing(router: Router, public_origin: &str) -> Router {
    router.layer(middleware::from_fn_with_state(
        public_origin.trim_end_matches('/').to_owned(),
        check_origin,
    ))
}

async fn check_origin(State(expected): State<String>, request: Request, next: Next) -> Response {
    let read = matches!(*request.method(), Method::GET | Method::HEAD);
    let mut origins = request.headers().get_all(header::ORIGIN).iter();
    let same = matches!((origins.next(), origins.next()), (Some(o), None) if o.as_bytes() == expected.as_bytes());
    if read || same {
        next.run(request).await
    } else {
        ApiError(Error::Forbidden("The request came from another site.".into())).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::post;
    use tower::ServiceExt;

    #[tokio::test]
    async fn writes_need_the_origin() {
        let app = browser_facing(Router::new().route("/x", post(|| async {})), "https://notes.test");
        for (origin, want) in [
            (None, 403),
            (Some("https://evil.test"), 403),
            (Some("null"), 403),
            (Some("https://notes.test"), 200),
        ] {
            let mut request = Request::post("/x");
            if let Some(o) = origin {
                request = request.header("origin", o);
            }
            let response = app
                .clone()
                .oneshot(request.body(axum::body::Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status().as_u16(), want);
        }
    }

    #[test]
    fn cookie_parsing() {
        let read = |c: &str| {
            let mut h = HeaderMap::new();
            h.insert(header::COOKIE, c.parse().unwrap());
            session_token(&h)
        };
        assert_eq!(read("a=b; __Host-session=tok").unwrap().expose(), "tok");
        for bad in ["a=b", "__Host-session=", "__Host-session=a; __Host-session=b"] {
            assert!(read(bad).is_err());
        }
    }
}
