//! What every HTTP service shares: request ids, request logs, the Origin check, the session
//! cookie and strict JSON bodies.

use crate::config::Limits;
use crate::error::{Code, Error, Result};
use crate::log;
use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::{HeaderMap, Method, header, request::Parts};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use serde::de::DeserializeOwned;
use std::time::Instant;

pub const SESSION_COOKIE: &str = "__Host-session";
pub const REQUEST_ID_HEADER: &str = "x-request-id";

/// 256 random bits as hex.
pub fn new_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| Error::internal(format!("no random bytes: {e}")))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

pub fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value.to_owned())
}

/// The session token of a request. Whether it is live is the database's decision.
pub struct Session(pub String);

impl<S: Send + Sync> FromRequestParts<S> for Session {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self> {
        cookie(&parts.headers, SESSION_COOKIE).filter(|v| !v.is_empty()).map(Session).ok_or_else(Error::unauthenticated)
    }
}

/// A JSON body that answers with our error shape.
pub struct Body<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Body<T> {
    type Rejection = Error;
    async fn from_request(request: Request, state: &S) -> Result<Self> {
        match Json::<T>::from_request(request, state).await {
            Ok(Json(value)) => Ok(Body(value)),
            Err(e) if e.status() == 413 => Err(Error::too_large()),
            Err(_) => Err(Error::invalid("That request isn't valid.")),
        }
    }
}

/// A name, title or label: one line, trimmed, no control or direction-override characters.
pub fn clean_line(text: &str, max: usize) -> Result<String> {
    let text = text.trim();
    let bad = |c: char| c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    if text.is_empty() || text.chars().count() > max || text.chars().any(bad) {
        return Err(Error::invalid(format!("Use 1 to {max} characters on one line.")));
    }
    Ok(text.to_owned())
}

type IdLengths = std::ops::RangeInclusive<usize>;

fn request_id(request: &Request, lengths: &IdLengths) -> String {
    let sent = request.headers().get(REQUEST_ID_HEADER).and_then(|v| v.to_str().ok());
    sent.filter(|v| lengths.contains(&v.len()) && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        .map_or_else(|| uuid::Uuid::new_v4().simple().to_string(), str::to_owned)
}

async fn request_log(lengths: IdLengths, request: Request, next: Next) -> Response {
    let id = request_id(&request, &lengths);
    let method = request.method().clone();
    // The route pattern, not the path: paths carry ids and queries carry file names.
    let matched = request.extensions().get::<axum::extract::MatchedPath>();
    let route = matched.map(|p| p.as_str().to_owned()).unwrap_or_default();
    log::REQUEST_ID.scope(id, log::ACCOUNT.scope(Default::default(), timed(method, route, request, next))).await
}

async fn timed(method: Method, route: String, request: Request, next: Next) -> Response {
    let started = Instant::now();
    let response = next.run(request).await;
    if route != "/health" {
        log_request(&method, &route, &response, started);
    }
    response
}

fn log_request(method: &Method, route: &str, response: &Response, started: Instant) {
    log::info(
        "request",
        serde_json::json!({
            "method": method.as_str(),
            "route": route,
            "status": response.status().as_u16(),
            "error_code": response.extensions().get::<Code>(),
            "duration_ms": started.elapsed().as_millis() as u64,
        }),
    );
}

/// Every write must come from our own pages. There is no CORS.
async fn same_origin(origin: std::sync::Arc<str>, request: Request, next: Next) -> Response {
    let safe = matches!(*request.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    let sent = request.headers().get(header::ORIGIN).and_then(|v| v.to_str().ok());
    if !safe && sent != Some(&*origin) {
        return Error::forbidden("That request didn't come from this site.").into_response();
    }
    next.run(request).await
}

/// Wraps a service's routes. `origin` is set for services a browser reaches. `body_limit` is the
/// most a request body may hold, in bytes; a route that takes more says so itself.
pub fn service(router: Router, origin: Option<&str>, body_limit: usize, limits: &Limits) -> Router {
    let lengths = limits.request_id_min_chars..=limits.request_id_max_chars;
    let router = router.layer(axum::extract::DefaultBodyLimit::max(body_limit));
    let router = match origin {
        Some(origin) => {
            let origin: std::sync::Arc<str> = origin.trim_end_matches('/').into();
            router.layer(axum::middleware::from_fn(move |r, n| same_origin(origin.clone(), r, n)))
        }
        None => router,
    };
    let health = axum::routing::get(|| async { "ok" });
    router.route("/health", health).layer(axum::middleware::from_fn(move |r, n| request_log(lengths.clone(), r, n)))
}

pub async fn serve(address: &str, router: Router) -> std::io::Result<()> {
    let stop = Shutdown::listen()?;
    let listener = tokio::net::TcpListener::bind(address).await?;
    log::info("listening", serde_json::json!({"address": address}));
    axum::serve(listener, router).with_graceful_shutdown(async move { stop.wait().await }).await
}

/// Whether the process has been told to stop. It listens from the moment it is made, so a signal
/// that arrives between waits, or while something else is running, is not lost.
#[derive(Clone)]
pub struct Shutdown(tokio::sync::watch::Receiver<bool>);

impl Shutdown {
    /// Starts listening now. It fails if the process cannot watch for signals.
    pub fn listen() -> std::io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate())?;
        let (tx, rx) = tokio::sync::watch::channel(false);
        tokio::spawn(async move {
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            tx.send(true).ok();
            tx.closed().await;
        });
        Ok(Self(rx))
    }

    pub fn requested(&self) -> bool {
        *self.0.borrow()
    }

    pub async fn wait(&self) {
        // An error means the listener is gone, which only happens as the process ends.
        self.0.clone().wait_for(|stop| *stop).await.ok();
    }
}

/// For the tests of the services that run until told to stop: the sender says when.
#[cfg(any(test, feature = "testkit"))]
impl Shutdown {
    pub fn manual() -> (tokio::sync::watch::Sender<bool>, Self) {
        let (tx, rx) = tokio::sync::watch::channel(false);
        (tx, Self(rx))
    }
}

#[cfg(test)]
mod shutdown {
    use super::*;

    #[tokio::test]
    async fn nobody_has_asked_to_stop_yet() {
        assert!(!Shutdown::listen().unwrap().requested());
    }
}
