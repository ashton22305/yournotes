//! api: notes. A note is written through database functions, which make the versions and jobs.

use crate::api::{Api, Parts};
use crate::content::{delete, find_notebook};
use crate::store::{Doomed, Transaction};
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;
use yn_core::config::Limits;
use yn_core::error::{Error, Result};
use yn_core::location::{Location, Unit};
use yn_core::storage::JobQueue;
use yn_core::web::{Body, Session, clean_line};

/// The routes that save a note take a larger body than the others.
pub fn routes<P: Parts>(limits: &Limits) -> Router<Arc<Api<P>>> {
    let body = DefaultBodyLimit::max(limits.note_body_bytes());
    Router::new()
        .route("/api/notebooks/{id}/notes", get(list::<P>).post(add::<P>).layer(body))
        .route("/api/notes/{id}", get(one::<P>).patch(change::<P>).delete(remove::<P>).layer(body))
        .route("/api/notes/{id}/versions/{version}", get(version::<P>))
}

#[derive(Serialize, sqlx::FromRow)]
pub struct Note {
    pub id: Uuid,
    pub notebook: Uuid,
    pub title: String,
    /// Left out of the list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub version: Uuid,
    pub status: String,
    pub error: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub updated: time::OffsetDateTime,
}

async fn read(tx: &mut impl Transaction, id: Uuid) -> Result<Note> {
    tx.note(id).await?.ok_or_else(Error::not_found)
}

/// The notes of a notebook the caller has.
async fn listed<P: Parts>(app: &Api<P>, token: &str, notebook: Uuid) -> Result<Vec<Note>> {
    let mut tx = app.session(token).await?;
    find_notebook(&mut tx, notebook).await?;
    tx.notes(notebook).await
}

async fn list<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(notebook): Path<Uuid>,
) -> Result<Json<Vec<Note>>> {
    Ok(Json(listed(&app, &token, notebook).await?))
}

async fn one<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
) -> Result<Json<Note>> {
    let mut tx = app.session(&token).await?;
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
async fn wake(queue: &impl JobQueue, note: Uuid, job: Uuid) {
    if let Err(e) = queue.send(&job.to_string()).await {
        yn_core::log::error("queue_send_failed", serde_json::json!({"note_id": note, "detail": e.detail}));
    }
    yn_core::log::info("job_queued", serde_json::json!({"note_id": note, "job_id": job}));
}

async fn create<P: Parts>(app: &Api<P>, token: &str, notebook: Uuid, written: &Written) -> Result<(Note, Uuid)> {
    let (title, body) = written.checked(&app.limits)?;
    let mut tx = app.session(token).await?;
    let (id, job) = tx.create_note(notebook, &title, &body).await?;
    let made = read(&mut tx, id).await?;
    tx.commit().await?;
    Ok((made, job))
}

async fn add<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(notebook): Path<Uuid>,
    Body(written): Body<Written>,
) -> Result<(StatusCode, Json<Note>)> {
    let (note, job) = create(&app, &token, notebook, &written).await?;
    wake(&app.queue, note.id, job).await;
    Ok((StatusCode::CREATED, Json(note)))
}

/// The job is there only when the text changed.
async fn save<P: Parts>(app: &Api<P>, token: &str, id: Uuid, written: &Written) -> Result<(Note, Option<Uuid>)> {
    let (title, body) = written.checked(&app.limits)?;
    let mut tx = app.session(token).await?;
    let job = tx.save_note(id, &title, &body).await?;
    let saved = read(&mut tx, id).await?;
    tx.commit().await?;
    Ok((saved, job))
}

async fn change<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
    Body(written): Body<Written>,
) -> Result<Json<Note>> {
    let (note, job) = save(&app, &token, id, &written).await?;
    if let Some(job) = job {
        wake(&app.queue, id, job).await;
    }
    Ok(Json(note))
}

async fn remove<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
) -> Result<StatusCode> {
    delete(&app, &token, Doomed::Note, id).await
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

/// A version of a note, and whether the note has moved on since.
#[derive(sqlx::FromRow)]
pub struct VersionRow {
    pub title: String,
    pub body: String,
    pub created: time::OffsetDateTime,
    pub newer: bool,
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

async fn version<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path((note, version)): Path<(Uuid, Uuid)>,
) -> Result<Json<Version>> {
    let mut tx = app.session(&token).await?;
    let found = tx.note_version(version, note).await?;
    let VersionRow { title, body, created, newer } = found.ok_or_else(Error::not_found)?;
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
