//! What every HTTP service shares: error bodies, the session cookie, the Origin check, and the
//! outer layers that `crates/server` applies. Components register only their own routes; the
//! server wraps the merged router with [`finish`] (fallback, 405, health) and, for browser-facing
//! listeners, [`browser_facing`].

use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{FromRequest, FromRequestParts, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header, request::Parts};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::de::DeserializeOwned;
use std::net::IpAddr;
use yn_contracts::Error;
use yn_contracts::limits::{SESSION_COOKIE, SESSION_TTL};
use yn_contracts::secret::SessionToken;
use yn_contracts::wire::{HEADER_CLIENT_IP, HEALTH_PATH};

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
        if let Error::Internal(detail) = &self.0 {
            // The detail never holds content (contracts.md rule 4), and is never sent.
            tracing::error!(detail = %detail, "internal error");
        }
        let status = StatusCode::from_u16(self.0.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, Json(self.0.body())).into_response()
    }
}

/// The session cookie. Its presence does not mean it is valid: the database decides.
pub struct Session(pub SessionToken);

/// Exactly one non-empty `__Host-session` cookie, across every `Cookie` header. Other cookies,
/// including ones with non-ASCII bytes, are ignored.
pub fn session_token(headers: &HeaderMap) -> Result<SessionToken, Error> {
    let mut found = None;
    for value in headers.get_all(header::COOKIE) {
        for pair in value.as_bytes().split(|&b| b == b';') {
            let pair = pair.trim_ascii();
            let Some(eq) = pair.iter().position(|&b| b == b'=') else {
                continue;
            };
            if &pair[..eq] != SESSION_COOKIE.as_bytes() {
                continue;
            }
            let value = std::str::from_utf8(&pair[eq + 1..]).map_err(|_| Error::Unauthenticated)?;
            if found.is_some() || value.is_empty() || !value.bytes().all(|b| b.is_ascii_graphic()) {
                return Err(Error::Unauthenticated);
            }
            found = Some(SessionToken::new(value));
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

/// The browser's address as the proxy reported it in `x-yn-client-ip`. `None` if absent or
/// malformed, which rate limiters treat as one shared bucket.
pub struct ClientIp(pub Option<IpAddr>);

impl<S: Send + Sync> FromRequestParts<S> for ClientIp {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        let mut values = parts.headers.get_all(HEADER_CLIENT_IP).iter();
        let ip = match (values.next(), values.next()) {
            (Some(v), None) => v.to_str().ok().and_then(|s| s.trim().parse().ok()),
            _ => None,
        };
        Ok(Self(ip))
    }
}

/// `Json`, with rejections in the standard error body. The body must be a JSON object.
pub struct Body<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for Body<T> {
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, ApiError> {
        // The rejection text can echo the body, which may hold a password: never pass it on.
        let invalid = || ApiError(Error::Invalid("The request wasn't valid.".into()));
        match Json::<serde_json::Value>::from_request(request, state).await {
            Ok(Json(value)) if value.is_object() => serde_json::from_value(value).map(Self).map_err(|_| invalid()),
            Ok(_) => Err(invalid()),
            Err(JsonRejection::BytesRejection(r)) if r.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                Err(Error::TooLarge.into())
            }
            Err(_) => Err(invalid()),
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

/// `Query`, with rejections in the standard error body.
pub struct Params<T>(pub T);

impl<T: DeserializeOwned + Send, S: Send + Sync> FromRequestParts<S> for Params<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        axum::extract::Query::<T>::from_request_parts(parts, state)
            .await
            .map(|q| Self(q.0))
            .map_err(|_: QueryRejection| Error::Invalid("The request wasn't valid.".into()).into())
    }
}

/// Session tokens are hex (`canon::new_token`), so the header is always valid.
pub fn set_session_cookie(token: &SessionToken) -> Result<HeaderValue, Error> {
    if !token.expose().bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(Error::Internal("session token is not alphanumeric".into()));
    }
    Ok(cookie(token.expose(), SESSION_TTL.as_secs()))
}

pub fn clear_session_cookie() -> HeaderValue {
    cookie("", 0)
}

fn cookie(value: &str, max_age: u64) -> HeaderValue {
    let text = format!("{SESSION_COOKIE}={value}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age={max_age}");
    HeaderValue::from_str(&text).unwrap_or_else(|_| {
        HeaderValue::from_static("__Host-session=; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=0")
    })
}

/// `YN_PUBLIC_ORIGIN`, checked at startup: `https://host[:port]` (or `http://` for localhost),
/// lowercase, no path. A default port is dropped, as browsers leave it out of `Origin`.
pub fn public_origin(raw: &str) -> Result<String, Error> {
    let bad = || {
        Error::Invalid(format!(
            "YN_PUBLIC_ORIGIN must look like https://notes.example.com, not {raw:?}"
        ))
    };
    let origin = raw.trim().trim_end_matches('/').to_ascii_lowercase();
    let (scheme, rest) = origin.split_once("://").ok_or_else(bad)?;
    // A bracketed IPv6 address has colons of its own.
    let host_end = match rest.starts_with('[') {
        true => rest.find(']').ok_or_else(bad)? + 1,
        false => rest.find(':').unwrap_or(rest.len()),
    };
    let (host, tail) = rest.split_at(host_end);
    let port = match tail {
        "" => None,
        _ => Some(
            tail.strip_prefix(':')
                .and_then(|p| p.parse::<u16>().ok())
                .ok_or_else(bad)?,
        ),
    };
    let local = host == "localhost" || host == "127.0.0.1" || host == "[::1]";
    let ok = (scheme == "https" || (scheme == "http" && local))
        && !host.is_empty()
        && !rest.contains(['/', '?', '#', '@', ' ']);
    if !ok {
        return Err(bad());
    }
    let default = if scheme == "https" { 443 } else { 80 };
    Ok(match port.filter(|&p| p != default) {
        Some(p) => format!("{scheme}://{host}:{p}"),
        None => format!("{scheme}://{host}"),
    })
}

/// Wrap every browser-facing router: writes need exactly one `Origin`, equal to the public origin.
/// `origin` comes from [`public_origin`].
pub fn browser_facing(router: Router, origin: String) -> Router {
    router.layer(middleware::from_fn_with_state(origin, check_origin))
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

/// The outermost layers of every listener: `GET /healthz` (204), and `ErrorBody` for unknown
/// routes (404) and wrong methods (405).
pub fn finish(router: Router) -> Router {
    router
        .route(HEALTH_PATH, get(|| async { StatusCode::NO_CONTENT }))
        .fallback(|| async { ApiError(Error::NotFound) })
        .method_not_allowed_fallback(|| async {
            let body = Error::Invalid("That method isn't allowed here.".into()).body();
            (StatusCode::METHOD_NOT_ALLOWED, Json(body))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::{get, post};
    use tower::ServiceExt;

    async fn status(app: &Router, method: &str, origins: &[&str]) -> u16 {
        let mut request = Request::builder().method(method).uri("/x");
        for o in origins {
            request = request.header("origin", *o);
        }
        app.clone()
            .oneshot(request.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
            .as_u16()
    }

    #[tokio::test]
    async fn writes_need_exactly_the_origin() {
        let routes = Router::new().route(
            "/x",
            get(|| async {})
                .post(|| async {})
                .put(|| async {})
                .patch(|| async {})
                .delete(|| async {}),
        );
        let app = browser_facing(routes, public_origin("https://Notes.test/").unwrap());
        for method in ["POST", "PUT", "PATCH", "DELETE", "OPTIONS"] {
            for origins in [
                &[][..],
                &["https://evil.test"],
                &["null"],
                &["https://notes.test.evil.test"],
                &["https://notes.tes"],
                &["http://notes.test"],
                &["https://notes.test:444"],
                &["https://NOTES.test"],
                &["https://notes.test", "https://notes.test"],
                &["https://evil.test", "https://notes.test"],
            ] {
                assert_eq!(status(&app, method, origins).await, 403, "{method} {origins:?}");
            }
        }
        for method in ["POST", "PUT", "PATCH", "DELETE"] {
            assert_eq!(status(&app, method, &["https://notes.test"]).await, 200, "{method}");
        }
        assert_eq!(status(&app, "GET", &[]).await, 200);
        assert_eq!(status(&app, "GET", &["https://evil.test"]).await, 200);
    }

    #[test]
    fn origins_are_checked_at_startup() {
        assert_eq!(
            public_origin("https://Notes.Example.com/").unwrap(),
            "https://notes.example.com"
        );
        for (raw, want) in [
            ("https://notes.test:443", "https://notes.test"),
            ("https://notes.test:443/", "https://notes.test"),
            ("https://notes.test:8443", "https://notes.test:8443"),
            ("https://notes.test:80", "https://notes.test:80"),
            ("http://localhost:80", "http://localhost"),
            ("http://localhost:8080", "http://localhost:8080"),
            ("http://[::1]", "http://[::1]"),
            ("http://[::1]:80", "http://[::1]"),
            ("http://[::1]:8080", "http://[::1]:8080"),
        ] {
            assert_eq!(public_origin(raw).unwrap(), want, "{raw}");
        }
        for bad in [
            "notes.example.com",
            "http://notes.example.com",
            "https://notes.example.com/app",
            "https://u@x.com",
            "https://",
            "https://:443",
            "https://x.com:",
            "https://x.com:port",
            "https://x.com:70000",
            "http://[::1",
        ] {
            assert!(public_origin(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn cookie_parsing() {
        let read = |values: &[&[u8]]| {
            let mut h = HeaderMap::new();
            for v in values {
                h.append(header::COOKIE, HeaderValue::from_bytes(v).unwrap());
            }
            session_token(&h)
        };
        assert_eq!(read(&[b"a=b; __Host-session=tok"]).unwrap().expose(), "tok");
        assert_eq!(
            read(&[b"pref=\xc3\xa9t\xc3\xa9; __Host-session=tok"]).unwrap().expose(),
            "tok"
        );
        assert_eq!(read(&[b"a=b", b"__Host-session=tok"]).unwrap().expose(), "tok");
        for bad in [
            &[&b"a=b"[..]][..],
            &[b"__Host-session="],
            &[b"__Host-session=a; __Host-session=b"],
            &[b"__Host-session=a", b"__Host-session=b"],
            &[b"__host-session=tok"],
            &[b"x__Host-session=tok"],
            &[b"__Host-session=t\xc3\xa9"],
        ] {
            assert!(read(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn cookies_have_every_attribute() {
        let set = set_session_cookie(&SessionToken::new("abc123")).unwrap();
        assert_eq!(
            set.to_str().unwrap(),
            "__Host-session=abc123; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=2592000"
        );
        assert_eq!(
            clear_session_cookie().to_str().unwrap(),
            "__Host-session=; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=0"
        );
        assert!(set_session_cookie(&SessionToken::new("a;b")).is_err());
    }

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Login {
        #[allow(dead_code)]
        login: String,
    }

    async fn post_body(app: &Router, body: &'static str) -> (u16, String) {
        let request = Request::post("/b")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn bodies_are_objects_and_never_echoed() {
        let app = Router::new().route("/b", post(|Body(_): Body<Login>| async {}));
        assert_eq!(post_body(&app, r#"{"login":"ada"}"#).await.0, 200);
        for bad in [
            r#"["ada"]"#,
            r#""ada""#,
            r#"{"login":31337424242}"#,
            "{",
            r#"{"login":"ada","x":1}"#,
        ] {
            let (status, text) = post_body(&app, bad).await;
            assert_eq!(status, 422, "{bad}");
            assert!(!text.contains("31337"), "{text}");
        }
        let small = Router::new()
            .route("/b", post(|Body(_): Body<Login>| async {}))
            .layer(axum::extract::DefaultBodyLimit::max(8));
        assert_eq!(post_body(&small, r#"{"login":"ada"}"#).await.0, 413);
    }

    #[tokio::test]
    async fn unknown_routes_and_methods_are_error_bodies() {
        let app = finish(Router::new().route("/x", get(|| async {})));
        for (method, uri, want) in [("GET", "/nope", 404), ("POST", "/x", 405), ("GET", "/healthz", 204)] {
            let request = Request::builder()
                .method(method)
                .uri(uri)
                .body(axum::body::Body::empty())
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status().as_u16(), want, "{method} {uri}");
            if want != 204 {
                let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
                let body: yn_contracts::error::ErrorBody = serde_json::from_slice(&bytes).unwrap();
                assert!(!body.message.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn client_ip_comes_from_the_proxy_header_only() {
        async fn ip(headers: &[(&str, &str)]) -> Option<IpAddr> {
            let mut request = Request::get("/");
            for (k, v) in headers {
                request = request.header(*k, *v);
            }
            let (mut parts, _) = request.body(()).unwrap().into_parts();
            ClientIp::from_request_parts(&mut parts, &()).await.ok().unwrap().0
        }
        assert_eq!(
            ip(&[("x-yn-client-ip", "203.0.113.9")]).await,
            Some("203.0.113.9".parse().unwrap())
        );
        assert_eq!(ip(&[("x-forwarded-for", "203.0.113.9")]).await, None);
        assert_eq!(
            ip(&[("x-yn-client-ip", "1.1.1.1"), ("x-yn-client-ip", "2.2.2.2")]).await,
            None
        );
        assert_eq!(ip(&[("x-yn-client-ip", "not an ip")]).await, None);
    }
}
