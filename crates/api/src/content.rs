//! api: notebooks and files.

use crate::api::{Api, Live, Parts, TxOf};
use crate::store::{Doomed, Store, Transaction};
use axum::body::BodyDataStream;
use axum::extract::{Path, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use bytes::{Bytes, BytesMut};
use futures::StreamExt;
use futures::stream::Fuse;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;
use yn_core::config::Limits;
use yn_core::error::{Dependency, Error, Result};
use yn_core::location::Location;
use yn_core::media;
use yn_core::storage::{BlobStore, JobQueue};
use yn_core::web::{Body, Session, clean_line};

pub fn routes<P: Parts>() -> Router<Arc<Api<P>>> {
    Router::new()
        .route("/api/notebooks", get(list_notebooks::<P>).post(add_notebook::<P>))
        .route("/api/notebooks/{id}", get(notebook::<P>).patch(rename_notebook::<P>).delete(delete_notebook::<P>))
        .route(
            "/api/notebooks/{id}/sources",
            get(list_files::<P>).post(upload::<P>).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route("/api/sources/{id}", get(file::<P>).patch(change_file::<P>).delete(delete_file::<P>))
        .route("/api/sources/{id}/original", get(original::<P>))
        .route("/api/sources/{id}/text", get(text::<P>))
        .route("/api/pictures/{id}", get(picture::<P>))
        .route("/api/settings", get(settings::<P>))
}

#[derive(Serialize, sqlx::FromRow)]
pub struct Notebook {
    pub id: Uuid,
    pub name: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created: time::OffsetDateTime,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Named {
    name: String,
}

/// The few numbers the browser needs from the configuration.
async fn settings<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
) -> Result<Json<serde_json::Value>> {
    app.session(&token).await?;
    let l = &app.limits;
    let default_model = serde_json::json!({
        "name": l.default_model_name,
        "base_url": l.default_model_url,
        "model": l.default_model_id,
        "context_size": l.default_model_context,
        "capabilities": {"vision": false, "reasoning": l.default_model_reasoning},
    });
    Ok(Json(serde_json::json!({
        "file_poll_seconds": l.file_poll_seconds,
        "deletion_days": l.deletion_days,
        "default_model": default_model,
        "quiz_questions": {"default": l.quiz_default_questions, "max": l.quiz_max_questions},
    })))
}

async fn list_notebooks<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
) -> Result<Json<Vec<Notebook>>> {
    let mut tx = app.session(&token).await?;
    Ok(Json(tx.notebooks().await?))
}

pub async fn find_notebook(tx: &mut impl Transaction, id: Uuid) -> Result<()> {
    tx.has_notebook(id).await?.then_some(()).ok_or_else(Error::not_found)
}

async fn read_notebook(tx: &mut impl Transaction, id: Uuid) -> Result<Notebook> {
    tx.notebook(id).await?.ok_or_else(Error::not_found)
}

async fn notebook<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
) -> Result<Json<Notebook>> {
    let mut tx = app.session(&token).await?;
    Ok(Json(read_notebook(&mut tx, id).await?))
}

async fn add_notebook<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Body(body): Body<Named>,
) -> Result<(StatusCode, Json<Notebook>)> {
    let name = clean_line(&body.name, app.limits.name_chars)?;
    let mut tx = app.store.begin(&token).await?;
    let me = app.signed_in(&mut tx).await?;
    let id = tx.add_notebook(me, &name).await?;
    let made = read_notebook(&mut tx, id).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(made)))
}

async fn rename_notebook<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
    Body(body): Body<Named>,
) -> Result<Json<Notebook>> {
    let name = clean_line(&body.name, app.limits.name_chars)?;
    let mut tx = app.session(&token).await?;
    tx.rename_notebook(id, &name).await?;
    let renamed = read_notebook(&mut tx, id).await?;
    tx.commit().await?;
    Ok(Json(renamed))
}

/// Runs one of the delete functions. The stored files are queued in file_cleanup; maintenance
/// removes them.
pub(super) async fn delete<P: Parts>(app: &Api<P>, token: &str, what: Doomed, id: Uuid) -> Result<StatusCode> {
    let mut tx = app.session(token).await?;
    tx.delete(what, id).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_notebook<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
) -> Result<StatusCode> {
    delete(&app, &token, Doomed::Notebook, id).await
}

async fn delete_file<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
) -> Result<StatusCode> {
    delete(&app, &token, Doomed::File, id).await
}

#[derive(Serialize)]
struct Progress {
    parsed: bool,
    chunks_total: i32,
    chunks_embedded: i32,
}

/// The link a saved copy came from: whether a later copy has been saved, why the last refresh failed,
/// and whether any copy of it can be searched.
#[derive(Serialize)]
struct Linked {
    id: Uuid,
    url: String,
    newer: bool,
    error: Option<String>,
    searchable: bool,
}

#[derive(Serialize)]
pub(super) struct FileView {
    pub(super) id: Uuid,
    notebook: Uuid,
    title: String,
    label: Option<String>,
    #[serde(rename = "type")]
    media_type: String,
    size: i64,
    status: String,
    progress: Progress,
    error: Option<String>,
    notice: Option<String>,
    pictures_pending: i64,
    pages: i32,
    #[serde(with = "time::serde::rfc3339")]
    created: time::OffsetDateTime,
    link: Option<Linked>,
}

#[derive(sqlx::FromRow)]
pub struct FileRow {
    pub id: Uuid,
    pub notebook_id: Uuid,
    pub title: String,
    pub label: Option<String>,
    pub media_type: String,
    pub size_bytes: i64,
    pub status: String,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub pictures_pending: i64,
    pub pages: i32,
    pub parsed: bool,
    pub chunks_total: i32,
    pub chunks_embedded: i32,
    pub created_at: time::OffsetDateTime,
    pub link_id: Option<Uuid>,
    pub url: Option<String>,
    pub newer: bool,
    pub refresh_error: Option<String>,
    pub searchable: bool,
}

impl From<FileRow> for FileView {
    fn from(r: FileRow) -> Self {
        let (newer, error, searchable) = (r.newer, r.refresh_error, r.searchable);
        let link = r.link_id.zip(r.url).map(|(id, url)| Linked { id, url, newer, error, searchable });
        Self {
            id: r.id,
            notebook: r.notebook_id,
            title: r.title,
            label: r.label,
            media_type: media::split_charset(&r.media_type).0.to_owned(),
            size: r.size_bytes,
            status: r.status,
            progress: Progress { parsed: r.parsed, chunks_total: r.chunks_total, chunks_embedded: r.chunks_embedded },
            error: r.error,
            notice: r.notice,
            pictures_pending: r.pictures_pending,
            pages: r.pages,
            created: r.created_at,
            link,
        }
    }
}

pub(super) async fn read_file(tx: &mut impl Transaction, id: Uuid) -> Result<FileView> {
    Ok(tx.file(id).await?.ok_or_else(Error::not_found)?.into())
}

async fn file<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
) -> Result<Json<FileView>> {
    let mut tx = app.session(&token).await?;
    Ok(Json(read_file(&mut tx, id).await?))
}

async fn list_files<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(notebook): Path<Uuid>,
) -> Result<Json<Vec<FileView>>> {
    let mut tx = app.session(&token).await?;
    find_notebook(&mut tx, notebook).await?;
    Ok(Json(tx.files(notebook).await?.into_iter().map(FileView::from).collect()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileChange {
    title: Option<String>,
    /// An empty string clears it.
    label: Option<String>,
}

/// A change to a file as it is stored.
#[derive(Debug)]
pub struct Retitle {
    pub title: Option<String>,
    /// Whether the label is to be set, if only to nothing.
    pub relabel: bool,
    pub label: Option<String>,
}

impl FileChange {
    fn cleaned(self, limits: &Limits) -> Result<Retitle> {
        let title = self.title.map(|t| clean_line(&t, limits.name_chars)).transpose()?;
        let relabel = self.label.is_some();
        let label =
            self.label.filter(|l| !l.trim().is_empty()).map(|l| clean_line(&l, limits.label_chars)).transpose()?;
        Ok(Retitle { title, relabel, label })
    }
}

async fn change_file<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
    Body(body): Body<FileChange>,
) -> Result<Json<FileView>> {
    let change = body.cleaned(&app.limits)?;
    let mut tx = app.session(&token).await?;
    tx.change_file(id, &change).await?;
    let changed = read_file(&mut tx, id).await?;
    tx.commit().await?;
    Ok(Json(changed))
}

#[derive(Deserialize)]
struct Upload {
    filename: String,
}

async fn start_upload<P: Parts>(app: &Api<P>, token: &str, notebook: Uuid, named: (&str, &str)) -> Result<Uuid> {
    let mut tx = app.session(token).await?;
    let (title, media_type) = named;
    let id = tx.start_upload(notebook, title, media_type).await?;
    tx.commit().await?;
    Ok(id)
}

/// Best effort: maintenance sweeps what this misses.
pub(super) async fn abandon(store: &impl Store, token: &str, id: Uuid) -> Result<()> {
    let mut tx = store.begin(token).await?;
    tx.abandon_upload(id).await?;
    tx.commit().await
}

const STALLED: &str = "The upload stalled. Try again.";
pub(super) const INTERRUPTED: &str = "The upload was interrupted.";
const WRONG_KIND: &str = "Only PDF, Word, PowerPoint, PNG, JPEG, text and Markdown files can be added.";

/// The next piece of an upload, or `None` at its end.
async fn next_part(body: &mut Fuse<BodyDataStream>, stall: Duration) -> Result<Option<Bytes>> {
    let part = tokio::time::timeout(stall, body.next()).await.map_err(|_| Error::invalid(STALLED))?;
    part.transpose().map_err(|_| Error::invalid(INTERRUPTED))
}

/// An upload of which only the start has arrived: enough to tell what kind of file it is.
pub(super) struct Started {
    pub(super) start: BytesMut,
    body: Fuse<BodyDataStream>,
}

impl Started {
    pub(super) async fn read(request: Request, stall: Duration) -> Result<Self> {
        let mut body = request.into_body().into_data_stream().fuse();
        let mut start = BytesMut::new();
        while start.len() < media::START_BYTES {
            let Some(part) = next_part(&mut body, stall).await? else { break };
            start.extend_from_slice(&part);
        }
        Ok(Self { start, body })
    }
}

/// Text, Markdown, web pages and images have limits of their own.
pub(super) fn max_bytes(limits: &Limits, media_type: &str) -> u64 {
    if media::is_text(media_type) || media_type == media::HTML {
        limits.max_text_file_bytes()
    } else if media::is_image(media_type) {
        limits.max_image_bytes()
    } else {
        limits.max_file_bytes()
    }
}

/// The length the browser says the file has, if it does.
fn declared_length(request: &Request) -> Option<u64> {
    request.headers().get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()?.parse().ok())
}

/// What kind of file is arriving, refusing one that cannot be added or is said to be too large.
async fn begin(limits: &Limits, name: &str, request: Request) -> Result<(&'static str, Started)> {
    let declared = declared_length(&request);
    if declared.is_some_and(|n| n > limits.max_file_bytes()) {
        return Err(Error::too_large());
    }
    let started = Started::read(request, Duration::from_secs(limits.upload_stall_seconds)).await?;
    let media_type = media::of_upload(name, &started.start).ok_or_else(|| Error::invalid(WRONG_KIND))?;
    if declared.is_some_and(|n| n > max_bytes(limits, media_type)) {
        return Err(Error::too_large());
    }
    Ok((media_type, started))
}

/// Asked before the body is read, so a dead session or another's notebook is told so.
async fn may_add<P: Parts>(app: &Api<P>, token: &str, notebook: Uuid) -> Result<()> {
    let mut tx = app.session(token).await?;
    find_notebook(&mut tx, notebook).await
}

/// The body is the file itself. It goes to the file store in blocks; then one transaction applies
/// the duplicate rule and quota and records the job.
async fn upload<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(notebook): Path<Uuid>,
    Query(q): Query<Upload>,
    request: Request,
) -> Result<(StatusCode, Json<FileView>)> {
    let title = clean_line(&q.filename, app.limits.name_chars)?;
    may_add(&app, &token, notebook).await?;
    let (media_type, started) = begin(&app.limits, &q.filename, request).await?;
    let id = start_upload(&app, &token, notebook, (&title, media_type)).await?;
    let incoming = Incoming::new(&app, &token, id, max_bytes(&app.limits, media_type));
    let result = incoming.receive(started).await;
    if result.is_err() {
        abandon(&app.store, &token, id).await?;
    }
    let (job, view) = result?;
    Ok((queued(&app.queue, job, view.id).await, Json(view)))
}

/// Tells the worker of a new job, if there is one, and says how the request went.
pub(super) async fn queued(queue: &impl JobQueue, job: Option<Uuid>, id: Uuid) -> StatusCode {
    let Some(job) = job else {
        return StatusCode::OK;
    };
    // A lost message is sent again by maintenance, so a failure here is not the upload's.
    if let Err(e) = queue.send(&job.to_string()).await {
        yn_core::log::error("queue_send_failed", serde_json::json!({"file_id": id, "detail": e.detail}));
    }
    yn_core::log::info("job_queued", serde_json::json!({"file_id": id}));
    StatusCode::ACCEPTED
}

/// Still alive: only an upload with no activity is swept.
async fn touch(store: &impl Store, token: &str, id: Uuid) -> Result<()> {
    let mut tx = store.begin(token).await?;
    tx.touch_upload(id).await?;
    tx.commit().await
}

/// A file that has arrived whole.
pub struct Arrived {
    pub hash: Vec<u8>,
    pub size: i64,
}

/// What has arrived of one upload so far.
pub(super) struct Incoming<'a, P: Parts = Live> {
    app: &'a Api<P>,
    token: &'a str,
    id: Uuid,
    buffer: BytesMut,
    hash: Sha256,
    size: u64,
    max: u64,
    blocks: u32,
    last_touch: std::time::Instant,
    /// For a fetched link: the type it turned out to be.
    pub(super) link_type: Option<String>,
}

impl<'a, P: Parts> Incoming<'a, P> {
    pub(super) fn new(app: &'a Api<P>, token: &'a str, id: Uuid, max: u64) -> Self {
        let (buffer, hash, last_touch) = (BytesMut::new(), Sha256::new(), std::time::Instant::now());
        Self { app, token, id, buffer, hash, size: 0, max, blocks: 0, last_touch, link_type: None }
    }

    fn stall(&self) -> Duration {
        Duration::from_secs(self.app.limits.upload_stall_seconds)
    }

    async fn read(&mut self, mut body: Fuse<BodyDataStream>) -> Result<()> {
        loop {
            let part = next_part(&mut body, self.stall()).await?;
            let end = part.is_none();
            self.keep_alive().await?;
            if let Some(part) = part {
                self.take(&part)?;
            }
            self.flush(end).await?;
            if end {
                return Ok(());
            }
        }
    }

    pub(super) async fn receive(mut self, started: Started) -> Result<(Option<Uuid>, FileView)> {
        self.take(&started.start)?;
        self.read(started.body).await?;
        self.finish().await
    }

    async fn touch(&mut self) -> Result<()> {
        touch(&self.app.store, self.token, self.id).await?;
        self.last_touch = std::time::Instant::now();
        Ok(())
    }

    /// A slow trickle is still life: show it at least as often as the stall limit.
    async fn keep_alive(&mut self) -> Result<()> {
        if self.last_touch.elapsed() >= self.stall() {
            self.touch().await?;
        }
        Ok(())
    }

    fn take(&mut self, part: &[u8]) -> Result<()> {
        self.size += part.len() as u64;
        if self.size > self.max {
            return Err(Error::too_large());
        }
        self.hash.update(part);
        self.buffer.extend_from_slice(part);
        Ok(())
    }

    async fn flush(&mut self, end: bool) -> Result<()> {
        let size = self.app.limits.upload_block_bytes();
        while self.buffer.len() >= size || (end && !self.buffer.is_empty()) {
            let block = self.buffer.split_to(self.buffer.len().min(size)).freeze();
            self.app.blobs.put_block(&self.id.to_string(), self.blocks, block).await?;
            self.blocks += 1;
            self.touch().await?;
        }
        Ok(())
    }

    /// The job to run, and the file it is for. A link fetched unchanged has no job, and its file is
    /// the copy already there.
    async fn record(&self, tx: &mut TxOf<P>) -> Result<(Option<Uuid>, Uuid)> {
        let arrived = Arrived { hash: self.hash.clone().finalize().to_vec(), size: self.size as i64 };
        let Some(media_type) = self.link_type.as_deref() else {
            let job = tx.finish_upload(self.id, &arrived).await?;
            return Ok((Some(job), self.id));
        };
        tx.finish_link(self.id, media_type, &arrived).await
    }

    async fn finish(self) -> Result<(Option<Uuid>, FileView)> {
        self.app.blobs.commit(&self.id.to_string(), self.blocks).await?;
        let mut tx = self.app.store.begin(self.token).await?;
        let (job, id) = match self.record(&mut tx).await {
            Ok(recorded) => recorded,
            Err(e) => {
                self.app.blobs.delete(&self.id.to_string()).await.ok();
                return Err(e);
            }
        };
        let view = read_file(&mut tx, id).await?;
        tx.commit().await?;
        Ok((job, view))
    }
}

/// A PDF is shown in the browser; anything else is downloaded. The name is percent-encoded, so
/// nothing in it can break out of the header.
fn file_headers(title: &str, media_type: &str) -> [(header::HeaderName, String); 4] {
    let title = media::download_name(title, media_type);
    let name = url::form_urlencoded::byte_serialize(title.as_bytes()).collect::<String>().replace('+', "%20");
    let shown = if media_type == media::PDF { "inline" } else { "attachment" };
    let charset = if media::is_text(media_type) { "; charset=utf-8" } else { "" };
    [
        (header::CONTENT_TYPE, format!("{media_type}{charset}")),
        (header::CONTENT_DISPOSITION, format!("{shown}; filename*=UTF-8''{name}")),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        (header::CACHE_CONTROL, "private, no-store".to_owned()),
    ]
}

async fn original<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
) -> Result<Response> {
    let mut tx = app.session(&token).await?;
    let view = read_file(&mut tx, id).await?;
    drop(tx);
    if view.status == "uploading" {
        return Err(Error::not_found());
    }
    let stored = app.blobs.get(&id.to_string()).await.map_err(|e| {
        if e.code == yn_core::error::Code::NotFound { Error::unavailable(Dependency::FileStore) } else { e }
    })?;
    let body = axum::body::Body::from_stream(stored.bytes_stream());
    Ok((file_headers(&view.title, &view.media_type), body).into_response())
}

#[derive(Serialize, sqlx::FromRow)]
pub struct TextUnit {
    #[sqlx(json)]
    pub location: Location,
    pub text: String,
}

#[derive(Serialize)]
struct FileText {
    title: String,
    units: Vec<TextUnit>,
}

/// The picture of a page, or an uploaded image, shown in the browser. Another's is not found.
async fn picture<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
) -> Result<Response> {
    let mut tx = app.session(&token).await?;
    let found = tx.picture_type(id).await?;
    drop(tx);
    let media_type = found.ok_or_else(Error::not_found)?;
    let stored = app.blobs.get(&id.to_string()).await?;
    let headers = [
        (header::CONTENT_TYPE, media_type),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        (header::CACHE_CONTROL, "private, no-store".to_owned()),
    ];
    Ok((headers, axum::body::Body::from_stream(stored.bytes_stream())).into_response())
}

/// What was read from a file, unit by unit.
async fn text<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
) -> Result<Json<FileText>> {
    let mut tx = app.session(&token).await?;
    let title = read_file(&mut tx, id).await?.title;
    let units = tx.segments(id).await?;
    Ok(Json(FileText { title, units }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_files_have_their_own_size_limit() {
        let limits = Limits::defaults().unwrap();
        assert_eq!(max_bytes(&limits, media::MARKDOWN), limits.max_text_file_bytes());
        assert_eq!(max_bytes(&limits, media::HTML), limits.max_text_file_bytes());
        assert_eq!(max_bytes(&limits, media::PDF), limits.max_file_bytes());
        assert_eq!(max_bytes(&limits, media::JPEG), limits.max_image_bytes());
    }

    #[test]
    fn only_a_pdf_is_shown_in_the_browser() {
        let [kind, disposition, ..] = file_headers("a b\".pdf", media::PDF);
        assert_eq!((kind.1.as_str(), disposition.1.as_str()), (media::PDF, "inline; filename*=UTF-8''a%20b%22.pdf"));
        let [kind, disposition, ..] = file_headers("n.md", media::MARKDOWN);
        assert_eq!(kind.1, "text/markdown; charset=utf-8");
        assert!(disposition.1.starts_with("attachment;"));
    }

    #[tokio::test]
    async fn the_start_of_an_upload_is_gathered_from_small_pieces() {
        let pieces = ["%P", "DF", "-1.7 and", " more"].map(Ok::<_, std::io::Error>);
        let request = Request::new(axum::body::Body::from_stream(futures::stream::iter(pieces)));
        let started = Started::read(request, Duration::from_secs(1)).await.unwrap();
        assert_eq!(&started.start[..], b"%PDF-1.7 and");
    }
}
