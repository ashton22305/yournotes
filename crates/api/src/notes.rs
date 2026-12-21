//! api: notes. A note is written through database functions, which make the versions and jobs.

use crate::api::Api;
use crate::content::{delete, find_notebook};
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;
use yn_core::config::Limits;
use yn_core::db::{self, Tx};
use yn_core::error::{Error, Result};
use yn_core::location::{Location, Unit};
use yn_core::storage::JobQueue;
use yn_core::web::{Body, Session, clean_line};

/// The routes that save a note take a larger body than the others.
pub fn routes(limits: &Limits) -> Router<Arc<Api>> {
    let body = DefaultBodyLimit::max(limits.note_body_bytes());
    Router::new()
        .route("/api/notebooks/{id}/notes", get(list).post(add).layer(body))
        .route("/api/notes/{id}", get(one).patch(change).delete(remove).layer(body))
        .route("/api/notes/{id}/versions/{version}", get(version))
}

#[derive(Serialize, sqlx::FromRow)]
struct Note {
    id: Uuid,
    notebook: Uuid,
    title: String,
    /// Left out of the list.
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<String>,
    version: Uuid,
    status: String,
    error: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    updated: time::OffsetDateTime,
}

const COLUMNS: &str = "SELECT n.id, n.notebook_id AS notebook, n.title, v.id AS version,
    CASE WHEN v.ready THEN 'ready' WHEN v.error IS NOT NULL THEN 'failed' ELSE 'processing' END AS status,
    v.error, n.updated_at AS updated,";
const FROM: &str = "FROM note n JOIN note_version v ON v.id = n.current_version";

async fn read(tx: &mut Tx, id: Uuid) -> Result<Note> {
    let sql = sqlx::AssertSqlSafe(format!("{COLUMNS} v.body {FROM} WHERE n.id = $1"));
    sqlx::query_as(sql).bind(id).fetch_optional(&mut **tx).await?.ok_or_else(Error::not_found)
}

/// The notes of a notebook the caller has.
async fn listed(app: &Api, token: &str, notebook: Uuid) -> Result<Vec<Note>> {
    let mut tx = db::as_session(&app.db, token).await?;
    app.signed_in(&mut tx).await?;
    find_notebook(&mut tx, notebook).await?;
    let which = "WHERE n.notebook_id = $1 ORDER BY n.created_at, n.id";
    let sql = sqlx::AssertSqlSafe(format!("{COLUMNS} NULL::text AS body {FROM} {which}"));
    Ok(sqlx::query_as(sql).bind(notebook).fetch_all(&mut *tx).await?)
}

async fn list(
    State(app): State<Arc<Api>>,
    Session(token): Session,
    Path(notebook): Path<Uuid>,
) -> Result<Json<Vec<Note>>> {
    Ok(Json(listed(&app, &token, notebook).await?))
}

async fn one(State(app): State<Arc<Api>>, Session(token): Session, Path(id): Path<Uuid>) -> Result<Json<Note>> {
    let mut tx = db::as_session(&app.db, &token).await?;
    app.signed_in(&mut tx).await?;
    Ok(Json(read(&mut tx, id).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Written {
    title: String,
    body: String,
}

impl Written {
    /// The title and body as they are stored.
    fn checked(&self, limits: &Limits) -> Result<(String, String)> {
        let title = clean_line(&self.title, limits.name_chars)?;
        let max = limits.max_note_chars;
        let body = yn_core::units::decode(self.body.as_bytes()).filter(|b| b.chars().count() <= max);
        let refused = || Error::invalid(format!("A note holds up to {max} characters of text."));
        Ok((title, body.ok_or_else(refused)?))
    }
}

/// Tells the worker. A lost message is sent again by maintenance, so a failure is not the request's.
async fn wake(app: &Api, note: Uuid, job: Uuid) {
    if let Err(e) = app.queue.send(&job.to_string()).await {
        yn_core::log::error("queue_send_failed", serde_json::json!({"note_id": note, "detail": e.detail}));
    }
    yn_core::log::info("job_queued", serde_json::json!({"note_id": note, "job_id": job}));
}

async fn create(app: &Api, token: &str, notebook: Uuid, written: &Written) -> Result<(Note, Uuid)> {
    let (title, body) = written.checked(&app.limits)?;
    let mut tx = db::as_session(&app.db, token).await?;
    app.signed_in(&mut tx).await?;
    let make = "SELECT note_id, job_id FROM create_note($1, $2, $3, $4)";
    let query = sqlx::query_as(make).bind(notebook).bind(title).bind(body).bind(yn_core::log::request_id());
    let (id, job): (Uuid, Uuid) = query.fetch_one(&mut *tx).await?;
    let made = read(&mut tx, id).await?;
    tx.commit().await?;
    Ok((made, job))
}

async fn add(
    State(app): State<Arc<Api>>,
    Session(token): Session,
    Path(notebook): Path<Uuid>,
    Body(written): Body<Written>,
) -> Result<(StatusCode, Json<Note>)> {
    let (note, job) = create(&app, &token, notebook, &written).await?;
    wake(&app, note.id, job).await;
    Ok((StatusCode::CREATED, Json(note)))
}

/// The job is there only when the text changed.
async fn save(app: &Api, token: &str, id: Uuid, written: &Written) -> Result<(Note, Option<Uuid>)> {
    let (title, body) = written.checked(&app.limits)?;
    let mut tx = db::as_session(&app.db, token).await?;
    app.signed_in(&mut tx).await?;
    let query = sqlx::query_as("SELECT save_note($1, $2, $3, $4)").bind(id).bind(title).bind(body);
    let (job,): (Option<Uuid>,) = query.bind(yn_core::log::request_id()).fetch_one(&mut *tx).await?;
    let saved = read(&mut tx, id).await?;
    tx.commit().await?;
    Ok((saved, job))
}

async fn change(
    State(app): State<Arc<Api>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
    Body(written): Body<Written>,
) -> Result<Json<Note>> {
    let (note, job) = save(&app, &token, id, &written).await?;
    if let Some(job) = job {
        wake(&app, id, job).await;
    }
    Ok(Json(note))
}

async fn remove(State(app): State<Arc<Api>>, Session(token): Session, Path(id): Path<Uuid>) -> Result<StatusCode> {
    delete(&app, &token, "SELECT delete_note($1)", id).await
}

#[derive(Serialize)]
struct Shown {
    location: Location,
    text: String,
}

impl From<Unit> for Shown {
    fn from(unit: Unit) -> Self {
        Self { location: unit.location, text: unit.text }
    }
}

/// A note as it was, which is what a citation of it opens.
#[derive(Serialize)]
struct Version {
    title: String,
    units: Vec<Shown>,
    #[serde(with = "time::serde::rfc3339")]
    created: time::OffsetDateTime,
    newer: bool,
}

const VERSION: &str = "SELECT n.title, v.body, v.created_at, v.id IS DISTINCT FROM n.current_version
    FROM note_version v JOIN note n ON n.id = v.note_id WHERE v.id = $1 AND n.id = $2";

async fn version(
    State(app): State<Arc<Api>>,
    Session(token): Session,
    Path((note, version)): Path<(Uuid, Uuid)>,
) -> Result<Json<Version>> {
    let mut tx = db::as_session(&app.db, &token).await?;
    app.signed_in(&mut tx).await?;
    let found = sqlx::query_as(VERSION).bind(version).bind(note).fetch_optional(&mut *tx).await?;
    let (title, body, created, newer): (String, String, time::OffsetDateTime, bool) =
        found.ok_or_else(Error::not_found)?;
    let units = yn_core::units::markdown(&body, app.limits.max_heading_chars).into_iter().map(Shown::from).collect();
    Ok(Json(Version { title, units, created, newer }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(body: &str) -> Written {
        Written { title: " Cells ".into(), body: body.into() }
    }

    #[test]
    fn a_note_is_clean_text_of_bounded_length() {
        let limits = Limits::defaults().unwrap();
        let checked = written("a\r\nb").checked(&limits).unwrap();
        assert_eq!(checked, ("Cells".to_owned(), "a\nb".to_owned()));
        assert!(written(&"é".repeat(limits.max_note_chars)).checked(&limits).is_ok());
        assert!(written(&"é".repeat(limits.max_note_chars + 1)).checked(&limits).is_err());
        assert!(written("a\0b").checked(&limits).is_err());
    }
}
