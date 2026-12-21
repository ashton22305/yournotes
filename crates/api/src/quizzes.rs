//! api: quizzes and attempts at them. The answer key and a question's sources are sent only once
//! that question has been answered in the attempt being read.

use crate::api::{Api, Parts};
use crate::chat::{Citation, shown};
use crate::content::{delete, find_notebook};
use crate::store::{Doomed, Transaction};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;
use yn_core::error::{Error, Result};
use yn_core::storage::JobQueue;
use yn_core::web::{Body, Session};

pub fn routes<P: Parts>() -> Router<Arc<Api<P>>> {
    Router::new()
        .route("/api/notebooks/{id}/quizzes", get(list::<P>).post(add::<P>))
        .route("/api/quizzes/{id}", get(one::<P>).delete(remove::<P>))
        .route("/api/quizzes/{id}/attempts", post(begin::<P>))
        .route("/api/attempts/{id}", get(attempt::<P>))
        .route("/api/attempts/{id}/answers", post(answer::<P>))
}

#[derive(Serialize, sqlx::FromRow)]
pub struct Quiz {
    pub id: Uuid,
    pub title: String,
    pub requested: i32,
    /// How many questions it has.
    pub questions: i64,
    pub status: String,
    pub error: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created: time::OffsetDateTime,
}

async fn read(tx: &mut impl Transaction, id: Uuid) -> Result<Quiz> {
    tx.quiz(id).await?.ok_or_else(Error::not_found)
}

async fn list<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(notebook): Path<Uuid>,
) -> Result<Json<Vec<Quiz>>> {
    let mut tx = app.session(&token).await?;
    find_notebook(&mut tx, notebook).await?;
    Ok(Json(tx.quizzes(notebook).await?))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wanted {
    pub count: i32,
    pub files: Vec<Uuid>,
    pub notes: Vec<Uuid>,
}

fn check_count(count: i32, max: i32) -> Result<()> {
    if !(1..=max).contains(&count) {
        return Err(Error::invalid(format!("Ask for 1 to {max} questions.")));
    }
    Ok(())
}

async fn create<P: Parts>(app: &Api<P>, token: &str, notebook: Uuid, wanted: &Wanted) -> Result<(Quiz, Uuid)> {
    check_count(wanted.count, app.limits.quiz_max_questions)?;
    let mut tx = app.session(token).await?;
    let title_chars = i32::try_from(app.limits.title_chars).unwrap_or(i32::MAX);
    let (id, job) = tx.create_quiz(notebook, wanted, title_chars).await?;
    let made = read(&mut tx, id).await?;
    tx.commit().await?;
    Ok((made, job))
}

async fn add<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(notebook): Path<Uuid>,
    Body(wanted): Body<Wanted>,
) -> Result<(StatusCode, Json<Quiz>)> {
    let (quiz, job) = create(&app, &token, notebook, &wanted).await?;
    // A lost message is sent again by maintenance, so a failure here is not the request's.
    if let Err(e) = app.queue.send(&job.to_string()).await {
        yn_core::log::error("queue_send_failed", serde_json::json!({"quiz_id": quiz.id, "detail": e.detail}));
    }
    yn_core::log::info("job_queued", serde_json::json!({"quiz_id": quiz.id, "job_id": job}));
    Ok((StatusCode::ACCEPTED, Json(quiz)))
}

/// One sitting, as listed with its quiz.
#[derive(Serialize, sqlx::FromRow)]
pub struct Sitting {
    pub id: Uuid,
    pub answered: i64,
    pub correct: i64,
    #[serde(with = "time::serde::rfc3339")]
    pub created: time::OffsetDateTime,
}

#[derive(Serialize)]
struct Detail {
    #[serde(flatten)]
    quiz: Quiz,
    attempts: Vec<Sitting>,
}

async fn one<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
) -> Result<Json<Detail>> {
    let mut tx = app.session(&token).await?;
    let quiz = read(&mut tx, id).await?;
    let attempts = tx.sittings(id).await?;
    Ok(Json(Detail { quiz, attempts }))
}

async fn remove<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
) -> Result<StatusCode> {
    delete(&app, &token, Doomed::Quiz, id).await
}

#[derive(sqlx::FromRow)]
pub struct QuestionRow {
    pub id: Uuid,
    pub number: i32,
    pub body: String,
    pub options: Vec<String>,
    pub choice: Option<i32>,
    /// The key, which the query leaves out until there is a choice.
    pub correct: Option<i32>,
    /// `deleted` or `changed` when a file, link or note it came from no longer is what it was.
    pub mark: Option<String>,
}

#[derive(Serialize)]
struct Given {
    choice: i32,
    correct: i32,
    citations: Vec<serde_json::Value>,
}

#[derive(Serialize)]
struct Asked {
    id: Uuid,
    number: i32,
    text: String,
    options: Vec<String>,
    mark: Option<String>,
    answer: Option<Given>,
}

fn asked(row: QuestionRow, citations: &[Citation]) -> Asked {
    let given = row.choice.zip(row.correct).map(|(choice, correct)| {
        let citations = citations.iter().filter(|c| c.message_id == row.id).map(shown).collect();
        Given { choice, correct, citations }
    });
    Asked { id: row.id, number: row.number, text: row.body, options: row.options, mark: row.mark, answer: given }
}

async fn read_questions(tx: &mut impl Transaction, attempt: Uuid) -> Result<Vec<Asked>> {
    let rows = tx.questions(attempt).await?;
    let citations = tx.quiz_citations(attempt).await?;
    Ok(rows.into_iter().map(|row| asked(row, &citations)).collect())
}

#[derive(Serialize)]
struct Attempt {
    id: Uuid,
    quiz: Uuid,
    title: String,
    questions: Vec<Asked>,
}

async fn read_attempt(tx: &mut impl Transaction, id: Uuid) -> Result<Attempt> {
    let (quiz, title) = tx.attempt_quiz(id).await?.ok_or_else(Error::not_found)?;
    Ok(Attempt { id, quiz, title, questions: read_questions(tx, id).await? })
}

async fn attempt<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
) -> Result<Json<Attempt>> {
    let mut tx = app.session(&token).await?;
    Ok(Json(read_attempt(&mut tx, id).await?))
}

async fn begin<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(quiz): Path<Uuid>,
) -> Result<(StatusCode, Json<Attempt>)> {
    let mut tx = app.session(&token).await?;
    let Some(id) = tx.begin_attempt(quiz).await? else {
        read(&mut tx, quiz).await?;
        return Err(Error::conflict("That quiz isn't ready."));
    };
    let attempt = read_attempt(&mut tx, id).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(attempt)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    question: Uuid,
    /// Counted from 0.
    choice: i32,
}

/// Records a choice, once.
async fn respond(tx: &mut impl Transaction, attempt: Uuid, given: &Choice) -> Result<()> {
    let options = tx.option_count(attempt, given.question).await?.ok_or_else(Error::not_found)?;
    if !(0..options).contains(&given.choice) {
        return Err(Error::invalid("Choose one of the options."));
    }
    if tx.respond(attempt, given.question, given.choice).await? == 0 {
        return Err(Error::conflict("That question is already answered."));
    }
    Ok(())
}

/// Answers one question, and returns it with the key and its sources.
async fn answer<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
    Body(given): Body<Choice>,
) -> Result<Json<Asked>> {
    let mut tx = app.session(&token).await?;
    respond(&mut tx, id, &given).await?;
    let questions = read_questions(&mut tx, id).await?;
    tx.commit().await?;
    questions.into_iter().find(|q| q.id == given.question).map(Json).ok_or_else(Error::not_found)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_quiz_has_from_one_to_the_most_questions() {
        let ok = |n| super::check_count(n, 20).is_ok();
        assert_eq!([ok(0), ok(1), ok(20), ok(21)], [false, true, true, false]);
    }
}
