//! api: links. Adding one, or asking for it again, has the fetcher bring what it points to, which
//! is then stored and read like an upload. Each saved copy is a file of its own, so an old answer
//! still opens the copy it used.

use crate::api::Api;
use crate::content::{FileView, INTERRUPTED, Incoming, Started, abandon, max_bytes, queued};
use axum::extract::{Path, Request, State};
use axum::http::{StatusCode, header};
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use std::sync::Arc;
use std::time::Duration;
use url::Url;
use uuid::Uuid;
use yn_core::db;
use yn_core::error::{Error, Result};
use yn_core::netguard::page_url;
use yn_core::web::{Body, Session, clean_line};

pub fn routes() -> Router<Arc<Api>> {
    Router::new().route("/api/notebooks/{id}/links", post(add)).route("/api/links/{id}/refresh", post(refresh))
}

const NOT_READ: &str = "That link doesn't lead to a web page or a kind of file yournotes reads.";
const BROKEN_OFF: &str = "That address stopped sending part way. Try again.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewLink {
    url: String,
}

/// The address as it is kept.
fn checked(raw: &str, max: usize) -> Result<Url> {
    let url = page_url(raw)?;
    if url.as_str().chars().count() > max {
        return Err(Error::invalid(format!("A web address holds up to {max} characters.")));
    }
    Ok(url)
}

/// What a new link is called until it is renamed: its address without the scheme.
fn title_of(url: &Url, max: usize) -> Result<String> {
    let named = url.as_str().split_once("://").map_or(url.as_str(), |(_, rest)| rest);
    let short: String = named.trim_end_matches('/').chars().take(max).collect();
    clean_line(&short, max)
}

/// What a fetched reply says it holds, and the path it came from in the end.
fn described(reply: &reqwest::Response) -> (String, String) {
    let header = |name: &str| reply.headers().get(name).and_then(|v| v.to_str().ok()).unwrap_or_default();
    let from = Url::parse(header(yn_fetcher::fetcher::FINAL_URL)).map(|u| u.path().to_owned());
    (from.unwrap_or_default(), header(header::CONTENT_TYPE.as_str()).to_owned())
}

/// The upload path speaks of an upload that was interrupted; here the site stopped sending.
fn of_a_link(e: Error) -> Error {
    if e.message == INTERRUPTED { Error::invalid(BROKEN_OFF) } else { e }
}

/// Fetches `url` into the upload `id`: the job to run, and the copy that is now the latest.
async fn fetch_into(app: &Api, token: &str, id: Uuid, url: &str) -> Result<(Option<Uuid>, FileView)> {
    // The fetcher has its own time limit; this one only guards against it never answering.
    let stall = Duration::from_secs(app.limits.upload_stall_seconds);
    let timeout = Duration::from_secs(app.limits.fetch_seconds) + stall;
    let reply = yn_fetcher::fetcher::ask(&app.http, &app.fetcher_url, url, timeout).await?;
    let (path, said) = described(&reply);
    let request = Request::new(axum::body::Body::from_stream(reply.bytes_stream()));
    let started = Started::read(request, stall).await.map_err(|_| Error::invalid(BROKEN_OFF))?;
    let media_type = yn_core::media::of_link(&path, &said, &started.start).ok_or_else(|| Error::invalid(NOT_READ))?;
    let mut incoming = Incoming::new(app, token, id, max_bytes(&app.limits, media_type));
    let page = media_type == yn_core::media::HTML;
    incoming.link_type = Some(if page { yn_core::media::page_type(&said) } else { media_type.to_owned() });
    incoming.receive(started).await.map_err(of_a_link)
}

/// Fetches into an upload just opened, giving the upload up if that fails.
async fn save(app: &Api, token: &str, id: Uuid, url: &str) -> Result<(StatusCode, Json<FileView>)> {
    let result = fetch_into(app, token, id, url).await;
    if result.is_err() {
        abandon(app, token, id).await?;
    }
    let (job, view) = result?;
    Ok((queued(app, job, view.id).await, Json(view)))
}

/// Runs `work` to its end even if the request is given up, so that no upload is left half open.
async fn finished<T: Send + 'static>(work: impl Future<Output = Result<T>> + Send + 'static) -> Result<T> {
    yn_core::log::detached(work).await.map_err(Error::internal)?
}

/// Records the link and opens the upload for its first copy, before anything is fetched.
async fn start(app: &Api, token: &str, notebook: Uuid, url: &Url) -> Result<Uuid> {
    let title = title_of(url, app.limits.name_chars)?;
    let mut tx = db::as_session(&app.db, token).await?;
    app.signed_in(&mut tx).await?;
    let query = sqlx::query_as("SELECT start_link($1, $2, $3)").bind(notebook).bind(url.as_str()).bind(title);
    let (id,): (Uuid,) = query.fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(id)
}

async fn add(
    State(app): State<Arc<Api>>,
    Session(token): Session,
    Path(notebook): Path<Uuid>,
    Body(body): Body<NewLink>,
) -> Result<(StatusCode, Json<FileView>)> {
    let url = checked(&body.url, app.limits.max_url_chars)?;
    finished(async move {
        let id = start(&app, &token, notebook, &url).await?;
        save(&app, &token, id, url.as_str()).await
    })
    .await
}

/// Opens the upload for a link's next copy: its id, and the address to fetch.
async fn restart(app: &Api, token: &str, link: Uuid) -> Result<(Uuid, String)> {
    let mut tx = db::as_session(&app.db, token).await?;
    app.signed_in(&mut tx).await?;
    let (id,): (Uuid,) = sqlx::query_as("SELECT start_refresh($1)").bind(link).fetch_one(&mut *tx).await?;
    let (url,): (String,) = sqlx::query_as("SELECT url FROM link WHERE id = $1").bind(link).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok((id, url))
}

async fn refresh(
    State(app): State<Arc<Api>>,
    Session(token): Session,
    Path(link): Path<Uuid>,
) -> Result<(StatusCode, Json<FileView>)> {
    finished(async move {
        let (id, url) = restart(&app, &token, link).await?;
        save(&app, &token, id, &url).await
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_broken_transfer_is_the_sites_and_other_refusals_are_kept() {
        assert_eq!(of_a_link(Error::invalid(INTERRUPTED)).message, BROKEN_OFF);
        assert_eq!(of_a_link(Error::too_large()).message, Error::too_large().message);
    }

    #[test]
    fn a_link_is_bounded_and_named_after_its_address() {
        let url = checked("https://x.example/a/?q=1", 100).unwrap();
        assert_eq!(title_of(&url, 100).unwrap(), "x.example/a/?q=1");
        assert_eq!(title_of(&checked("https://x.example/", 100).unwrap(), 100).unwrap(), "x.example");
        assert_eq!(title_of(&url, 4).unwrap(), "x.ex");
        assert_eq!(url.as_str().len(), 24);
        assert!(checked(url.as_str(), 24).is_ok());
        assert!(checked(url.as_str(), 23).is_err());
    }
}
