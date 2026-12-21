//! api: notebooks and files.

use crate::api::Api;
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
use yn_core::db::{self, Tx};
use yn_core::error::{Dependency, Error, Result};
use yn_core::location::Location;
use yn_core::media;
use yn_core::storage::{BlobStore, JobQueue};
use yn_core::web::{Body, Session, clean_line};

pub fn routes() -> Router<Arc<Api>> {
    Router::new()
        .route("/api/notebooks", get(list_notebooks).post(add_notebook))
        .route("/api/notebooks/{id}", get(notebook).patch(rename_notebook).delete(delete_notebook))
        .route(
            "/api/notebooks/{id}/sources",
            get(list_files).post(upload).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route("/api/sources/{id}", get(file).patch(change_file).delete(delete_file))
        .route("/api/sources/{id}/original", get(original))
        .route("/api/sources/{id}/text", get(text))
        .route("/api/pictures/{id}", get(picture))
        .route("/api/settings", get(settings))
}

#[derive(Serialize, sqlx::FromRow)]
struct Notebook {
    id: Uuid,
    name: String,
    #[serde(with = "time::serde::rfc3339")]
    created: time::OffsetDateTime,
}

const NOTEBOOK: &str = "SELECT id, name, created_at AS created FROM notebook";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Named {
    name: String,
}

/// The few numbers the browser needs from the configuration.
async fn settings(State(app): State<Arc<Api>>, Session(token): Session) -> Result<Json<serde_json::Value>> {
    let mut tx = db::as_session(&app.db, &token).await?;
    app.signed_in(&mut tx).await?;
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

async fn list_notebooks(State(app): State<Arc<Api>>, Session(token): Session) -> Result<Json<Vec<Notebook>>> {
    let mut tx = db::as_session(&app.db, &token).await?;
    app.signed_in(&mut tx).await?;
    let rows =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{NOTEBOOK} ORDER BY created_at DESC"))).fetch_all(&mut *tx).await?;
    Ok(Json(rows))
}

pub async fn find_notebook(tx: &mut Tx, id: Uuid) -> Result<()> {
    let found: Option<(i32,)> =
        sqlx::query_as("SELECT 1 FROM notebook WHERE id = $1").bind(id).fetch_optional(&mut **tx).await?;
    found.map(|_| ()).ok_or_else(Error::not_found)
}

async fn read_notebook(tx: &mut Tx, id: Uuid) -> Result<Notebook> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!("{NOTEBOOK} WHERE id = $1")))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(Error::not_found)
}

async fn notebook(
    State(app): State<Arc<Api>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
) -> Result<Json<Notebook>> {
    let mut tx = db::as_session(&app.db, &token).await?;
    app.signed_in(&mut tx).await?;
    Ok(Json(read_notebook(&mut tx, id).await?))
}

async fn add_notebook(
    State(app): State<Arc<Api>>,
    Session(token): Session,
    Body(body): Body<Named>,
) -> Result<(StatusCode, Json<Notebook>)> {
    let name = clean_line(&body.name, app.limits.name_chars)?;
    let mut tx = db::as_session(&app.db, &token).await?;
    let me = app.signed_in(&mut tx).await?;
    let (id,): (Uuid,) = sqlx::query_as("INSERT INTO notebook (account_id, name) VALUES ($1, $2) RETURNING id")
        .bind(me)
        .bind(name)
        .fetch_one(&mut *tx)
        .await?;
    let made = read_notebook(&mut tx, id).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(made)))
}

async fn rename_notebook(
    State(app): State<Arc<Api>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
    Body(body): Body<Named>,
) -> Result<Json<Notebook>> {
    let name = clean_line(&body.name, app.limits.name_chars)?;
    let mut tx = db::as_session(&app.db, &token).await?;
    app.signed_in(&mut tx).await?;
    sqlx::query("UPDATE notebook SET name = $2 WHERE id = $1").bind(id).bind(name).execute(&mut *tx).await?;
    let renamed = read_notebook(&mut tx, id).await?;
    tx.commit().await?;
    Ok(Json(renamed))
}

/// Runs one of the delete functions. The stored files are queued in file_cleanup; maintenance
/// removes them.
pub(super) async fn delete(app: &Api, token: &str, sql: &'static str, id: Uuid) -> Result<StatusCode> {
    let mut tx = db::as_session(&app.db, token).await?;
    app.signed_in(&mut tx).await?;
    sqlx::query(sql).bind(id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_notebook(
    State(app): State<Arc<Api>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
) -> Result<StatusCode> {
    delete(&app, &token, "SELECT delete_notebook($1)", id).await
}

async fn delete_file(State(app): State<Arc<Api>>, Session(token): Session, Path(id): Path<Uuid>) -> Result<StatusCode> {
    delete(&app, &token, "SELECT delete_source($1)", id).await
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
struct FileRow {
    id: Uuid,
    notebook_id: Uuid,
    title: String,
    label: Option<String>,
    media_type: String,
    size_bytes: i64,
    status: String,
    error: Option<String>,
    notice: Option<String>,
    pictures_pending: i64,
    pages: i32,
    parsed: bool,
    chunks_total: i32,
    chunks_embedded: i32,
    created_at: time::OffsetDateTime,
    link_id: Option<Uuid>,
    url: Option<String>,
    newer: bool,
    refresh_error: Option<String>,
    searchable: bool,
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

/// A later copy of the same link, once it has arrived. One that could not be read replaces nothing.
const NEWER: &str = "EXISTS (SELECT 1 FROM source n WHERE n.link_id = s.link_id
    AND n.created_at > s.created_at AND n.status NOT IN ('uploading', 'failed'))";

/// A copy that could not be read, of a link with one that is read or being read.
const PASSED_OVER: &str = "(s.status = 'failed' AND EXISTS (SELECT 1 FROM source n
    WHERE n.link_id = s.link_id AND n.status IN ('queued', 'processing', 'ready')))";

/// Why the link's last refresh failed, and whether any of its copies can be searched.
const OF_THE_LINK: &str = "(SELECT n.error FROM source n WHERE n.link_id = s.link_id
        AND n.created_at > s.created_at AND n.status = 'failed'
        ORDER BY n.created_at DESC LIMIT 1) AS refresh_error,
    EXISTS (SELECT 1 FROM source n JOIN chunk c ON c.source_id = n.id
        WHERE n.link_id = s.link_id AND n.status = 'ready') AS searchable";

const FILE: &str = "SELECT s.id, s.notebook_id, s.title, s.label, s.media_type, s.size_bytes, s.status, s.error,
    s.notice, s.pages, coalesce(j.parsed, false) AS parsed, coalesce(j.chunks_total, 0) AS chunks_total,
    coalesce(j.chunks_embedded, 0) AS chunks_embedded, s.created_at, s.link_id, l.url,
    (SELECT count(*) FROM picture p WHERE p.source_id = s.id AND p.state = 'pending') AS pictures_pending";
const FROM: &str = "FROM source s LEFT JOIN job j ON j.source_id = s.id LEFT JOIN link l ON l.id = s.link_id";

fn files_where(condition: &str) -> String {
    format!("{FILE}, {NEWER} AS newer, {OF_THE_LINK} {FROM} WHERE {condition}")
}

pub(super) async fn read_file(tx: &mut Tx, id: Uuid) -> Result<FileView> {
    let row: Option<FileRow> =
        sqlx::query_as(sqlx::AssertSqlSafe(files_where("s.id = $1"))).bind(id).fetch_optional(&mut **tx).await?;
    Ok(row.ok_or_else(Error::not_found)?.into())
}

async fn file(State(app): State<Arc<Api>>, Session(token): Session, Path(id): Path<Uuid>) -> Result<Json<FileView>> {
    let mut tx = db::as_session(&app.db, &token).await?;
    app.signed_in(&mut tx).await?;
    Ok(Json(read_file(&mut tx, id).await?))
}

async fn list_files(
    State(app): State<Arc<Api>>,
    Session(token): Session,
    Path(notebook): Path<Uuid>,
) -> Result<Json<Vec<FileView>>> {
    let mut tx = db::as_session(&app.db, &token).await?;
    app.signed_in(&mut tx).await?;
    find_notebook(&mut tx, notebook).await?;
    // A link is listed once, as its latest copy, where it was added.
    let listed =
        files_where(&format!("s.notebook_id = $1 AND s.status <> 'uploading' AND NOT {NEWER} AND NOT {PASSED_OVER}"));
    let sql = sqlx::AssertSqlSafe(format!("{listed} ORDER BY coalesce(l.created_at, s.created_at)"));
    let rows: Vec<FileRow> = sqlx::query_as(sql).bind(notebook).fetch_all(&mut *tx).await?;
    Ok(Json(rows.into_iter().map(FileView::from).collect()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileChange {
    title: Option<String>,
    /// An empty string clears it.
    label: Option<String>,
}

async fn change_file(
    State(app): State<Arc<Api>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
    Body(body): Body<FileChange>,
) -> Result<Json<FileView>> {
    let title = body.title.map(|t| clean_line(&t, app.limits.name_chars)).transpose()?;
    let relabel = body.label.is_some();
    let label =
        body.label.filter(|l| !l.trim().is_empty()).map(|l| clean_line(&l, app.limits.label_chars)).transpose()?;
    let mut tx = db::as_session(&app.db, &token).await?;
    app.signed_in(&mut tx).await?;
    sqlx::query(
        "UPDATE source SET title = coalesce($2, title), label = CASE WHEN $3 THEN $4 ELSE label END WHERE id = $1",
    )
    .bind(id)
    .bind(title)
    .bind(relabel)
    .bind(label)
    .execute(&mut *tx)
    .await?;
    let changed = read_file(&mut tx, id).await?;
    tx.commit().await?;
    Ok(Json(changed))
}

#[derive(Deserialize)]
struct Upload {
    filename: String,
}

async fn start_upload(app: &Api, token: &str, notebook: Uuid, title: &str, media_type: &str) -> Result<Uuid> {
    let mut tx = db::as_session(&app.db, token).await?;
    app.signed_in(&mut tx).await?;
    let start = "SELECT start_upload($1, $2, $3)";
    let (id,): (Uuid,) = sqlx::query_as(start).bind(notebook).bind(title).bind(media_type).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(id)
}

/// Best effort: maintenance sweeps what this misses.
pub(super) async fn abandon(app: &Api, token: &str, id: Uuid) -> Result<()> {
    let mut tx = db::as_session(&app.db, token).await?;
    sqlx::query("DELETE FROM source WHERE id = $1 AND status = 'uploading'").bind(id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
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
async fn begin(app: &Api, name: &str, request: Request) -> Result<(&'static str, Started)> {
    let declared = declared_length(&request);
    if declared.is_some_and(|n| n > app.limits.max_file_bytes()) {
        return Err(Error::too_large());
    }
    let started = Started::read(request, Duration::from_secs(app.limits.upload_stall_seconds)).await?;
    let media_type = media::of_upload(name, &started.start).ok_or_else(|| Error::invalid(WRONG_KIND))?;
    if declared.is_some_and(|n| n > max_bytes(&app.limits, media_type)) {
        return Err(Error::too_large());
    }
    Ok((media_type, started))
}

/// Asked before the body is read, so a dead session or another's notebook is told so.
async fn may_add(app: &Api, token: &str, notebook: Uuid) -> Result<()> {
    let mut tx = db::as_session(&app.db, token).await?;
    app.signed_in(&mut tx).await?;
    find_notebook(&mut tx, notebook).await
}

/// The body is the file itself. It goes to the file store in blocks; then one transaction applies
/// the duplicate rule and quota and records the job.
async fn upload(
    State(app): State<Arc<Api>>,
    Session(token): Session,
    Path(notebook): Path<Uuid>,
    Query(q): Query<Upload>,
    request: Request,
) -> Result<(StatusCode, Json<FileView>)> {
    let title = clean_line(&q.filename, app.limits.name_chars)?;
    may_add(&app, &token, notebook).await?;
    let (media_type, started) = begin(&app, &q.filename, request).await?;
    let id = start_upload(&app, &token, notebook, &title, media_type).await?;
    let incoming = Incoming::new(&app, &token, id, max_bytes(&app.limits, media_type));
    let result = incoming.receive(started).await;
    if result.is_err() {
        abandon(&app, &token, id).await?;
    }
    let (job, view) = result?;
    Ok((queued(&app, job, view.id).await, Json(view)))
}

/// Tells the worker of a new job, if there is one, and says how the request went.
pub(super) async fn queued(app: &Api, job: Option<Uuid>, id: Uuid) -> StatusCode {
    let Some(job) = job else {
        return StatusCode::OK;
    };
    // A lost message is sent again by maintenance, so a failure here is not the upload's.
    if let Err(e) = app.queue.send(&job.to_string()).await {
        yn_core::log::error("queue_send_failed", serde_json::json!({"file_id": id, "detail": e.detail}));
    }
    yn_core::log::info("job_queued", serde_json::json!({"file_id": id}));
    StatusCode::ACCEPTED
}

/// Still alive: only an upload with no activity is swept.
async fn touch(pool: &sqlx::PgPool, token: &str, id: Uuid) -> Result<()> {
    let mut tx = db::as_session(pool, token).await?;
    sqlx::query("UPDATE source SET touched_at = now() WHERE id = $1 AND status = 'uploading'")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// What has arrived of one upload so far.
pub(super) struct Incoming<'a> {
    app: &'a Api,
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

impl<'a> Incoming<'a> {
    pub(super) fn new(app: &'a Api, token: &'a str, id: Uuid, max: u64) -> Self {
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
        touch(&self.app.db, self.token, self.id).await?;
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
    async fn record(&self, tx: &mut Tx) -> Result<(Option<Uuid>, Uuid)> {
        let hash = self.hash.clone().finalize().to_vec();
        let (size, request) = (self.size as i64, yn_core::log::request_id());
        let Some(media_type) = self.link_type.as_deref() else {
            let finish = "SELECT finish_upload($1, $2, $3, $4)";
            let query = sqlx::query_as(finish).bind(self.id).bind(hash).bind(size).bind(request);
            let (job,): (Uuid,) = query.fetch_one(&mut **tx).await?;
            return Ok((Some(job), self.id));
        };
        let finish = "SELECT job_id, source_id FROM finish_link($1, $2, $3, $4, $5)";
        let query = sqlx::query_as(finish).bind(self.id).bind(media_type).bind(hash).bind(size).bind(request);
        Ok(query.fetch_one(&mut **tx).await?)
    }

    async fn finish(self) -> Result<(Option<Uuid>, FileView)> {
        self.app.blobs.commit(&self.id.to_string(), self.blocks).await?;
        let mut tx = db::as_session(&self.app.db, self.token).await?;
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

async fn original(State(app): State<Arc<Api>>, Session(token): Session, Path(id): Path<Uuid>) -> Result<Response> {
    let mut tx = db::as_session(&app.db, &token).await?;
    app.signed_in(&mut tx).await?;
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
struct TextUnit {
    #[sqlx(json)]
    location: Location,
    text: String,
}

#[derive(Serialize)]
struct FileText {
    title: String,
    units: Vec<TextUnit>,
}

/// The picture of a page, or an uploaded image, shown in the browser. Another's is not found.
async fn picture(State(app): State<Arc<Api>>, Session(token): Session, Path(id): Path<Uuid>) -> Result<Response> {
    let mut tx = db::as_session(&app.db, &token).await?;
    app.signed_in(&mut tx).await?;
    let find = "SELECT media_type FROM picture WHERE id = $1 AND media_type IS NOT NULL";
    let found: Option<(String,)> = sqlx::query_as(find).bind(id).fetch_optional(&mut *tx).await?;
    drop(tx);
    let (media_type,) = found.ok_or_else(Error::not_found)?;
    let stored = app.blobs.get(&id.to_string()).await?;
    let headers = [
        (header::CONTENT_TYPE, media_type),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        (header::CACHE_CONTROL, "private, no-store".to_owned()),
    ];
    Ok((headers, axum::body::Body::from_stream(stored.bytes_stream())).into_response())
}

/// What was read from a file, unit by unit.
async fn text(State(app): State<Arc<Api>>, Session(token): Session, Path(id): Path<Uuid>) -> Result<Json<FileText>> {
    let mut tx = db::as_session(&app.db, &token).await?;
    app.signed_in(&mut tx).await?;
    let title = read_file(&mut tx, id).await?.title;
    let units = "SELECT location, body AS text FROM segment WHERE source_id = $1 ORDER BY unit";
    let units = sqlx::query_as(units).bind(id).fetch_all(&mut *tx).await?;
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
