//! Fetches the page or file a link points to. It reaches the internet and holds no database access
//! and no keys. It refuses the addresses the gateway refuses, and checks every redirect again.

use axum::Router;
use axum::extract::State;
use axum::http::header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_TYPE, LOCATION, USER_AGENT};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;
use url::Url;
use yn_core::config::Limits;
use yn_core::error::{Code, Error, Result};
use yn_core::netguard::{Range, host_of, page_client, page_url};
use yn_core::web::Body;

/// The address the content came from in the end, after any redirects.
pub const FINAL_URL: &str = "x-final-url";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ask {
    pub url: String,
}

pub struct Fetcher {
    blocked: Vec<Range>,
    /// `host:port` that may be private: the test provider. Empty outside development.
    private: Vec<String>,
    timeout: Duration,
    max_redirects: usize,
    max_bytes: u64,
}

const NOT_REACHED: &str = "Couldn't reach that address. Check the link.";
const TOO_SLOW: &str = "That address took too long to answer.";
const NOT_ALLOWED: &str = "That address isn't allowed: a link must point to a public site.";

/// Where a redirect leads, held to the same rules as a link.
fn next_hop(from: &Url, response: &reqwest::Response) -> Result<Url> {
    let to = response.headers().get(LOCATION).and_then(|v| v.to_str().ok());
    let to = to.and_then(|v| from.join(v).ok()).ok_or_else(|| Error::invalid(NOT_REACHED))?;
    page_url(to.as_str())
}

impl Fetcher {
    pub fn new(limits: &Limits, private: &str) -> Result<Self> {
        let range = |text: &String| Range::parse(text).ok_or_else(|| Error::internal("a bad blocked range"));
        Ok(Self {
            blocked: limits.blocked_ranges.iter().map(range).collect::<Result<_>>()?,
            private: private.split(',').map(str::trim).filter(|p| !p.is_empty()).map(str::to_owned).collect(),
            timeout: Duration::from_secs(limits.fetch_seconds),
            max_redirects: limits.fetch_max_redirects,
            max_bytes: limits.max_file_bytes(),
        })
    }

    fn granted(&self, url: &Url) -> bool {
        let at = format!("{}:{}", host_of(url), url.port_or_known_default().unwrap_or_default());
        self.private.contains(&at)
    }

    /// One request to one checked address. The whole fetch has until `deadline`.
    async fn hop(&self, url: &Url, deadline: Instant) -> Result<reqwest::Response> {
        let client = page_client(url, self.granted(url), &self.blocked).await.map_err(|e| match e.code {
            Code::Forbidden => Error::forbidden(NOT_ALLOWED),
            Code::Unavailable => Error::invalid(NOT_REACHED),
            _ => e,
        })?;
        let request = client
            .get(url.clone())
            .header(USER_AGENT, "yournotes")
            .header(ACCEPT_ENCODING, "identity")
            .timeout(deadline.saturating_duration_since(Instant::now()));
        request.send().await.map_err(|e| Error::invalid(if e.is_timeout() { TOO_SLOW } else { NOT_REACHED }))
    }

    /// Follows redirects, a limited number, to what is there.
    async fn follow(&self, mut url: Url) -> Result<(Url, reqwest::Response)> {
        let deadline = Instant::now() + self.timeout;
        for _ in 0..=self.max_redirects {
            let response = tokio::time::timeout_at(deadline, self.hop(&url, deadline))
                .await
                .map_err(|_| Error::invalid(TOO_SLOW))??;
            if !response.status().is_redirection() {
                return Ok((url, response));
            }
            url = next_hop(&url, &response)?;
        }
        Err(Error::invalid("That link redirects too many times."))
    }

    /// Refuses an answer that is not the thing itself, or says it is too large.
    fn check(&self, response: &reqwest::Response) -> Result<()> {
        let status = response.status();
        if !status.is_success() {
            return Err(Error::invalid(format!("That address answered with an error ({}).", status.as_u16())));
        }
        let encoding = response.headers().get(CONTENT_ENCODING).map(|v| v.as_bytes());
        if encoding.is_some_and(|e| !e.eq_ignore_ascii_case(b"identity")) {
            return Err(Error::invalid("That address sent its content compressed, which can't be read."));
        }
        if response.content_length().is_some_and(|n| n > self.max_bytes) {
            return Err(Error::too_large());
        }
        Ok(())
    }
}

/// Passes what arrives straight on. The caller counts it against the size limit.
fn passed_on(url: &Url, response: reqwest::Response) -> Response {
    let said = response.headers().get(CONTENT_TYPE).cloned();
    let body = axum::body::Body::from_stream(response.bytes_stream());
    let mut out = ([(FINAL_URL, url.as_str().to_owned())], body).into_response();
    if let Some(said) = said {
        out.headers_mut().insert(CONTENT_TYPE, said);
    }
    out
}

async fn fetch(State(app): State<Arc<Fetcher>>, Body(ask): Body<Ask>) -> Result<Response> {
    let (url, response) = app.follow(page_url(&ask.url)?).await?;
    app.check(&response)?;
    Ok(passed_on(&url, response))
}

/// What the api asks the fetcher.
pub fn router(state: Arc<Fetcher>) -> Router {
    Router::new().route("/internal/fetch", post(fetch)).with_state(state)
}

/// The fetcher, as the api uses it. `FetcherClient` is the real one; `testkit::FakeFetcher` stands
/// in for it in tests.
pub trait Fetch: Send + Sync {
    /// What `url` points to, or the fetcher's refusal.
    fn ask(&self, url: &str, timeout: Duration) -> impl Future<Output = Result<reqwest::Response>> + Send;
}

/// Where the fetcher is.
#[derive(Clone)]
pub struct FetcherClient {
    pub http: reqwest::Client,
    pub url: String,
}

impl Fetch for FetcherClient {
    async fn ask(&self, url: &str, timeout: Duration) -> Result<reqwest::Response> {
        ask(&self.http, &self.url, url, timeout).await
    }
}

/// Asks the fetcher, at `fetcher`, for what `url` points to. A refusal is returned as it was given.
pub async fn ask(http: &reqwest::Client, fetcher: &str, url: &str, timeout: Duration) -> Result<reqwest::Response> {
    let down = || Error::unavailable(yn_core::error::Dependency::Fetcher);
    let response = http
        .post(format!("{}/internal/fetch", fetcher.trim_end_matches('/')))
        .header(yn_core::web::REQUEST_ID_HEADER, yn_core::log::request_id())
        .timeout(timeout)
        .json(&Ask { url: url.to_owned() })
        .send()
        .await
        .map_err(|_| down())?;
    if response.status().is_success() {
        return Ok(response);
    }
    Err(response.json::<Error>().await.unwrap_or_else(|_| down()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use axum::routing::get;

    async fn serve(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        at.to_string()
    }

    /// `/hop/n` redirects n times before it answers.
    async fn hop(axum::extract::Path(left): axum::extract::Path<u32>) -> Response {
        if left == 0 {
            return ([(CONTENT_TYPE, "text/html")], "<p>there").into_response();
        }
        (StatusCode::FOUND, [(LOCATION, format!("{}", left - 1))]).into_response()
    }

    async fn slow() -> &'static str {
        tokio::time::sleep(Duration::from_secs(5)).await;
        "late"
    }

    fn moved_to(address: &'static str) -> axum::routing::MethodRouter {
        get(move || async move { (StatusCode::MOVED_PERMANENTLY, [(LOCATION, address)]) })
    }

    async fn site() -> String {
        let moves = Router::new()
            .route("/metadata", moved_to("http://169.254.169.254/latest"))
            .route("/elsewhere", moved_to("http://127.0.0.1:1/"))
            .route("/scheme", moved_to("file:///etc/passwd"))
            .route("/nowhere", get(|| async { StatusCode::FOUND }));
        let pages = Router::new()
            .route("/hop/{left}", get(hop))
            .route("/gone", get(|| async { StatusCode::NOT_FOUND }))
            .route("/large", get(|| async { "123456789" }))
            .route("/full", get(|| async { "12345678" }))
            .route("/packed", get(|| async { ([(CONTENT_ENCODING, "gzip")], "x") }))
            .route("/plain", get(|| async { ([(CONTENT_ENCODING, "Identity")], "x") }))
            .route("/slow", get(slow));
        serve(moves.merge(pages)).await
    }

    fn fetcher(private: &str, limits: impl Fn(&mut Fetcher)) -> Fetcher {
        let mut fetcher = Fetcher::new(&Limits::defaults().unwrap(), private).unwrap();
        limits(&mut fetcher);
        fetcher
    }

    /// Serves a fetcher that may reach the test site, and nothing else that is private.
    async fn asking(limits: impl Fn(&mut Fetcher)) -> (String, String) {
        let site = site().await;
        let state = fetcher(&format!(" {site} , 127.0.0.1:2"), limits);
        (format!("http://{}", serve(router(Arc::new(state))).await), format!("http://{site}"))
    }

    async fn refused(at: &str, url: &str) -> (Code, String) {
        let e = ask(&reqwest::Client::new(), at, url, Duration::from_secs(10)).await.unwrap_err();
        (e.code, e.message)
    }

    #[tokio::test]
    async fn a_page_comes_back_with_where_it_was_found_after_a_few_redirects() {
        let (at, site) = asking(|_| {}).await;
        let reply = ask(&reqwest::Client::new(), &at, &format!("{site}/hop/5"), Duration::from_secs(10)).await.unwrap();
        assert_eq!(reply.headers()[FINAL_URL], format!("{site}/hop/0"));
        assert_eq!(reply.headers()[CONTENT_TYPE], "text/html");
        assert_eq!(reply.text().await.unwrap(), "<p>there");
        let six = refused(&at, &format!("{site}/hop/6")).await;
        assert_eq!(six, (Code::Invalid, "That link redirects too many times.".into()));
    }

    #[tokio::test]
    async fn every_hop_is_checked_like_the_first() {
        let (at, site) = asking(|_| {}).await;
        for path in ["http://127.0.0.1:1/", &format!("{site}/metadata"), &format!("{site}/elsewhere")] {
            assert_eq!(refused(&at, path).await, (Code::Forbidden, NOT_ALLOWED.into()), "{path}");
        }
        assert_eq!(refused(&at, &format!("{site}/scheme")).await.0, Code::Invalid);
        assert_eq!(refused(&at, "file:///etc/passwd").await.0, Code::Invalid);
        assert_eq!(refused(&at, &format!("{site}/nowhere")).await, (Code::Invalid, NOT_REACHED.into()));
        assert_eq!(refused(&at, "https://nothing.invalid/").await, (Code::Invalid, NOT_REACHED.into()));
    }

    #[tokio::test]
    async fn errors_compression_size_and_time_are_refused() {
        let (at, site) = asking(|f| (f.max_bytes, f.timeout) = (8, Duration::from_secs(1))).await;
        let gone = refused(&at, &format!("{site}/gone")).await;
        assert_eq!(gone, (Code::Invalid, "That address answered with an error (404).".into()));
        assert_eq!(refused(&at, &format!("{site}/packed")).await.0, Code::Invalid);
        assert_eq!(refused(&at, &format!("{site}/large")).await.0, Code::TooLarge);
        assert_eq!(refused(&at, &format!("{site}/slow")).await, (Code::Invalid, TOO_SLOW.into()));
        let http = reqwest::Client::new();
        assert_eq!(refused(&at, "http://127.0.0.1:2/").await, (Code::Invalid, NOT_REACHED.into()));
        for path in ["plain", "full"] {
            assert!(ask(&http, &at, &format!("{site}/{path}"), Duration::from_secs(10)).await.is_ok(), "{path}");
        }
    }

    #[tokio::test]
    async fn a_fetcher_that_is_not_there_is_unavailable() {
        assert_eq!(refused("http://127.0.0.1:1", "https://x.example/").await.0, Code::Unavailable);
    }
}
