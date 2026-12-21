//! api: notebooks and files.

use super::api::Api;
use crate::db::{self, Tx};
use crate::error::{Dependency, Error, Result};
use crate::web::{Body, Session, clean_line};
use axum::extract::{Path, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use bytes::BytesMut;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use uuid::Uuid;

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
/// How every PDF begins.
const PDF_MAGIC: &[u8] = b"%PDF-";

/// Whether the start of an upload says it is a PDF; `None` while too little has arrived to tell.
fn is_pdf(start: &[u8], end: bool) -> Option<bool> {
    (start.len() >= PDF_MAGIC.len() || end).then(|| start.starts_with(PDF_MAGIC))
}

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

#[derive(Serialize)]
struct FileView {
    id: Uuid,
    notebook: Uuid,
    title: String,
    label: Option<String>,
    #[serde(rename = "type")]
    media_type: String,
    size: i64,
    status: String,
    progress: Progress,
    error: Option<String>,
    pages: i32,
    #[serde(with = "time::serde::rfc3339")]
    created: time::OffsetDateTime,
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
    pages: i32,
    parsed: bool,
    chunks_total: i32,
    chunks_embedded: i32,
    created_at: time::OffsetDateTime,
}

impl From<FileRow> for FileView {
    fn from(r: FileRow) -> Self {
        Self {
            id: r.id,
            notebook: r.notebook_id,
            title: r.title,
            label: r.label,
            media_type: r.media_type,
            size: r.size_bytes,
            status: r.status,
            progress: Progress { parsed: r.parsed, chunks_total: r.chunks_total, chunks_embedded: r.chunks_embedded },
            error: r.error,
            pages: r.pages,
            created: r.created_at,
        }
    }
}

const FILE: &str = "SELECT s.id, s.notebook_id, s.title, s.label, s.media_type, s.size_bytes, s.status, s.error,
    s.pages, coalesce(j.parsed, false) AS parsed, coalesce(j.chunks_total, 0) AS chunks_total,
    coalesce(j.chunks_embedded, 0) AS chunks_embedded, s.created_at
    FROM source s LEFT JOIN job j ON j.source_id = s.id";

async fn read_file(tx: &mut Tx, id: Uuid) -> Result<FileView> {
    let row: Option<FileRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!("{FILE} WHERE s.id = $1")))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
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
    let rows: Vec<FileRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{FILE} WHERE s.notebook_id = $1 AND s.status <> 'uploading' ORDER BY s.created_at"
    )))
    .bind(notebook)
    .fetch_all(&mut *tx)
    .await?;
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

async fn start_upload(app: &Api, token: &str, notebook: Uuid, title: &str) -> Result<Uuid> {
    let mut tx = db::as_session(&app.db, token).await?;
    app.signed_in(&mut tx).await?;
    let start = "SELECT start_upload($1, $2, 'application/pdf')";
    let (id,): (Uuid,) = sqlx::query_as(start).bind(notebook).bind(title).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(id)
}

/// Best effort: maintenance sweeps what this misses.
async fn abandon(app: &Api, token: &str, id: Uuid) -> Result<()> {
    let mut tx = db::as_session(&app.db, token).await?;
    sqlx::query("DELETE FROM source WHERE id = $1 AND status = 'uploading'").bind(id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

/// The body is the PDF itself. It goes to the file store in blocks; then one transaction applies
/// the duplicate rule and quota and records the job.
async fn upload(
    State(app): State<Arc<Api>>,
    Session(token): Session,
    Path(notebook): Path<Uuid>,
    Query(q): Query<Upload>,
    request: Request,
) -> Result<(StatusCode, Json<FileView>)> {
    let title = clean_line(&q.filename, app.limits.name_chars)?;
    let declared = request.headers().get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
    if declared.is_some_and(|n| n > app.limits.max_file_bytes()) {
        return Err(Error::too_large());
    }
    let id = start_upload(&app, &token, notebook, &title).await?;
    let result = receive(&app, &token, id, request).await;
    if result.is_err() {
        abandon(&app, &token, id).await?;
    }
    let (job, view) = result?;
    // A lost message is sent again by maintenance, so a failure here is not the upload's.
    if let Err(e) = app.queue.send(&job.to_string()).await {
        crate::log::error("queue_send_failed", serde_json::json!({"file_id": id, "detail": e.detail}));
    }
    crate::log::info("job_queued", serde_json::json!({"file_id": id}));
    Ok((StatusCode::ACCEPTED, Json(view)))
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
struct Incoming<'a> {
    app: &'a Api,
    token: &'a str,
    id: Uuid,
    buffer: BytesMut,
    hash: Sha256,
    size: u64,
    blocks: u32,
    checked: bool,
    last_touch: std::time::Instant,
}

impl<'a> Incoming<'a> {
    fn new(app: &'a Api, token: &'a str, id: Uuid) -> Self {
        let (buffer, hash) = (BytesMut::new(), Sha256::new());
        Self { app, token, id, buffer, hash, size: 0, blocks: 0, checked: false, last_touch: std::time::Instant::now() }
    }

    fn stall(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.app.limits.upload_stall_seconds)
    }

    async fn read(&mut self, mut body: axum::body::BodyDataStream) -> Result<()> {
        loop {
            let part = tokio::time::timeout(self.stall(), body.next())
                .await
                .map_err(|_| Error::invalid("The upload stalled. Try again."))?;
            let end = part.is_none();
            self.keep_alive().await?;
            if let Some(part) = part {
                self.take(&part.map_err(|_| Error::invalid("The upload was interrupted."))?)?;
            }
            self.check_pdf(end)?;
            self.flush(end).await?;
            if end {
                return Ok(());
            }
        }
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
        if self.size > self.app.limits.max_file_bytes() {
            return Err(Error::too_large());
        }
        self.hash.update(part);
        self.buffer.extend_from_slice(part);
        Ok(())
    }

    fn check_pdf(&mut self, end: bool) -> Result<()> {
        if self.checked {
            return Ok(());
        }
        match is_pdf(&self.buffer, end) {
            Some(true) => self.checked = true,
            Some(false) => return Err(Error::invalid("Only PDF files can be added.")),
            None => {}
        }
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

    async fn record(&self, tx: &mut Tx) -> Result<Uuid> {
        let finish = "SELECT finish_upload($1, $2, $3, $4)";
        let query = sqlx::query_as(finish).bind(self.id).bind(self.hash.clone().finalize().to_vec());
        let (job,): (Uuid,) = query.bind(self.size as i64).bind(crate::log::request_id()).fetch_one(&mut **tx).await?;
        Ok(job)
    }

    async fn finish(self) -> Result<(Uuid, FileView)> {
        self.app.blobs.commit(&self.id.to_string(), self.blocks).await?;
        let mut tx = db::as_session(&self.app.db, self.token).await?;
        let job = match self.record(&mut tx).await {
            Ok(job) => job,
            Err(e) => {
                self.app.blobs.delete(&self.id.to_string()).await.ok();
                return Err(e);
            }
        };
        let view = read_file(&mut tx, self.id).await?;
        tx.commit().await?;
        Ok((job, view))
    }
}

async fn receive(app: &Api, token: &str, id: Uuid, request: Request) -> Result<(Uuid, FileView)> {
    let mut incoming = Incoming::new(app, token, id);
    incoming.read(request.into_body().into_data_stream()).await?;
    incoming.finish().await
}

/// The name is percent-encoded, so nothing in it can break out of the header.
fn inline_headers(title: &str) -> [(header::HeaderName, String); 4] {
    let name = url::form_urlencoded::byte_serialize(title.as_bytes()).collect::<String>().replace('+', "%20");
    [
        (header::CONTENT_TYPE, "application/pdf".to_owned()),
        (header::CONTENT_DISPOSITION, format!("inline; filename*=UTF-8''{name}")),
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
        if e.code == crate::error::Code::NotFound { Error::unavailable(Dependency::FileStore) } else { e }
    })?;
    let body = axum::body::Body::from_stream(stored.bytes_stream());
    Ok((inline_headers(&view.title), body).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pdf_is_told_from_the_first_bytes() {
        assert_eq!(is_pdf(b"%PDF", false), None, "too little to tell yet");
        assert_eq!(is_pdf(b"%PDF-1.7 ...", false), Some(true));
        assert_eq!(is_pdf(b"PK\x03\x04 zip!", false), Some(false));
        assert_eq!(is_pdf(b"%PD", true), Some(false), "a body that ended short is not a PDF");
        assert_eq!(is_pdf(b"", true), Some(false));
    }
}
