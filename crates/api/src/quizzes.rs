//! api: quizzes and attempts at them. The answer key and a question's sources are sent only once
//! that question has been answered in the attempt being read.

use crate::api::Api;
use crate::chat::{Citation, shown};
use crate::content::{delete, find_notebook};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;
use yn_core::db::{self, Tx};
use yn_core::error::{Error, Result};
use yn_core::storage::JobQueue;
use yn_core::web::{Body, Session};

pub fn routes() -> Router<Arc<Api>> {
    Router::new()
        .route("/api/notebooks/{id}/quizzes", get(list).post(add))
        .route("/api/quizzes/{id}", get(one).delete(remove))
        .route("/api/quizzes/{id}/attempts", post(begin))
        .route("/api/attempts/{id}", get(attempt))
        .route("/api/attempts/{id}/answers", post(answer))
}

#[derive(Serialize, sqlx::FromRow)]
struct Quiz {
    id: Uuid,
    title: String,
    requested: i32,
    /// How many questions it has.
    questions: i64,
    status: String,
    error: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    created: time::OffsetDateTime,
}

const QUIZ: &str = "SELECT q.id, q.title, q.requested,
    (SELECT count(*) FROM quiz_question x WHERE x.quiz_id = q.id) AS questions,
    q.status, q.error, q.created_at AS created FROM quiz q";

async fn read(tx: &mut Tx, id: Uuid) -> Result<Quiz> {
    let sql = sqlx::AssertSqlSafe(format!("{QUIZ} WHERE q.id = $1"));
    sqlx::query_as(sql).bind(id).fetch_optional(&mut **tx).await?.ok_or_else(Error::not_found)
}

/// A transaction as the signed-in caller.
async fn signed_in(app: &Api, token: &str) -> Result<Tx> {
    let mut tx = db::as_session(&app.db, token).await?;
    app.signed_in(&mut tx).await?;
    Ok(tx)
}

async fn list(
    State(app): State<Arc<Api>>,
    Session(token): Session,
    Path(notebook): Path<Uuid>,
) -> Result<Json<Vec<Quiz>>> {
    let mut tx = signed_in(&app, &token).await?;
    find_notebook(&mut tx, notebook).await?;
    let sql = sqlx::AssertSqlSafe(format!("{QUIZ} WHERE q.notebook_id = $1 ORDER BY q.created_at DESC"));
    Ok(Json(sqlx::query_as(sql).bind(notebook).fetch_all(&mut *tx).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wanted {
    count: i32,
    files: Vec<Uuid>,
    notes: Vec<Uuid>,
}

fn check_count(count: i32, max: i32) -> Result<()> {
    if !(1..=max).contains(&count) {
        return Err(Error::invalid(format!("Ask for 1 to {max} questions.")));
    }
    Ok(())
}

const CREATE: &str = "SELECT quiz_id, job_id FROM create_quiz($1, $2, $3, $4, $5, $6)";

async fn create(app: &Api, token: &str, notebook: Uuid, wanted: &Wanted) -> Result<(Quiz, Uuid)> {
    check_count(wanted.count, app.limits.quiz_max_questions)?;
    let mut tx = signed_in(app, token).await?;
    let title_chars = i32::try_from(app.limits.title_chars).unwrap_or(i32::MAX);
    let query = sqlx::query_as(CREATE).bind(notebook).bind(&wanted.files).bind(&wanted.notes).bind(wanted.count);
    let query = query.bind(title_chars).bind(yn_core::log::request_id());
    let (id, job): (Uuid, Uuid) = query.fetch_one(&mut *tx).await?;
    let made = read(&mut tx, id).await?;
    tx.commit().await?;
    Ok((made, job))
}

async fn add(
    State(app): State<Arc<Api>>,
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
struct Sitting {
    id: Uuid,
    answered: i64,
    correct: i64,
    #[serde(with = "time::serde::rfc3339")]
    created: time::OffsetDateTime,
}

const SITTINGS: &str = "SELECT a.id, count(r.question_id) AS answered,
    count(*) FILTER (WHERE r.choice = q.correct) AS correct, a.created_at AS created
    FROM quiz_attempt a LEFT JOIN quiz_response r ON r.attempt_id = a.id
    LEFT JOIN quiz_question q ON q.id = r.question_id
    WHERE a.quiz_id = $1 GROUP BY a.id ORDER BY a.created_at DESC";

#[derive(Serialize)]
struct Detail {
    #[serde(flatten)]
    quiz: Quiz,
    attempts: Vec<Sitting>,
}

async fn one(State(app): State<Arc<Api>>, Session(token): Session, Path(id): Path<Uuid>) -> Result<Json<Detail>> {
    let mut tx = signed_in(&app, &token).await?;
    let quiz = read(&mut tx, id).await?;
    let attempts = sqlx::query_as(SITTINGS).bind(id).fetch_all(&mut *tx).await?;
    Ok(Json(Detail { quiz, attempts }))
}

async fn remove(State(app): State<Arc<Api>>, Session(token): Session, Path(id): Path<Uuid>) -> Result<StatusCode> {
    delete(&app, &token, "SELECT delete_quiz($1)", id).await
}

#[derive(sqlx::FromRow)]
struct QuestionRow {
    id: Uuid,
    number: i32,
    body: String,
    options: Vec<String>,
    choice: Option<i32>,
    /// The key, which the query leaves out until there is a choice.
    correct: Option<i32>,
    /// `deleted` or `changed` when a file, link or note it came from no longer is what it was.
    mark: Option<String>,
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

const QUESTIONS: &str = "SELECT q.id, q.number, q.body, q.options, r.choice,
    CASE WHEN r.choice IS NOT NULL THEN q.correct END AS correct,
    (SELECT CASE WHEN bool_or(num_nonnulls(c.source_id, c.note_version_id) = 0) THEN 'deleted'
                 WHEN bool_or(v.id <> n.current_version OR EXISTS (SELECT 1 FROM source later
                      WHERE later.link_id = s.link_id AND later.created_at > s.created_at
                        AND later.status = 'ready')) THEN 'changed' END
     FROM quiz_citation c LEFT JOIN note_version v ON v.id = c.note_version_id
     LEFT JOIN note n ON n.id = v.note_id LEFT JOIN source s ON s.id = c.source_id
     WHERE c.question_id = q.id) AS mark
    FROM quiz_attempt a JOIN quiz_question q ON q.quiz_id = a.quiz_id
    LEFT JOIN quiz_response r ON r.attempt_id = a.id AND r.question_id = q.id
    WHERE a.id = $1 ORDER BY q.number";
/// Only of questions already answered in this attempt. `message_id` is the question here.
const CITATIONS: &str = "SELECT c.question_id AS message_id, c.number, c.source_id AS file, v.note_id AS note,
    c.note_version_id AS version, c.source_title AS title, c.location, NULL::uuid AS picture
    FROM quiz_citation c JOIN quiz_response r ON r.question_id = c.question_id AND r.attempt_id = $1
    LEFT JOIN note_version v ON v.id = c.note_version_id ORDER BY c.number";

async fn read_questions(tx: &mut Tx, attempt: Uuid) -> Result<Vec<Asked>> {
    let rows: Vec<QuestionRow> = sqlx::query_as(QUESTIONS).bind(attempt).fetch_all(&mut **tx).await?;
    let citations: Vec<Citation> = sqlx::query_as(CITATIONS).bind(attempt).fetch_all(&mut **tx).await?;
    Ok(rows.into_iter().map(|row| asked(row, &citations)).collect())
}

#[derive(Serialize)]
struct Attempt {
    id: Uuid,
    quiz: Uuid,
    title: String,
    questions: Vec<Asked>,
}

async fn read_attempt(tx: &mut Tx, id: Uuid) -> Result<Attempt> {
    let find = "SELECT q.id, q.title FROM quiz_attempt a JOIN quiz q ON q.id = a.quiz_id WHERE a.id = $1";
    let found: Option<(Uuid, String)> = sqlx::query_as(find).bind(id).fetch_optional(&mut **tx).await?;
    let (quiz, title) = found.ok_or_else(Error::not_found)?;
    Ok(Attempt { id, quiz, title, questions: read_questions(tx, id).await? })
}

async fn attempt(State(app): State<Arc<Api>>, Session(token): Session, Path(id): Path<Uuid>) -> Result<Json<Attempt>> {
    let mut tx = signed_in(&app, &token).await?;
    Ok(Json(read_attempt(&mut tx, id).await?))
}

const BEGIN: &str = "INSERT INTO quiz_attempt (account_id, notebook_id, quiz_id)
    SELECT account_id, notebook_id, id FROM quiz WHERE id = $1 AND status = 'ready' RETURNING id";

async fn begin(
    State(app): State<Arc<Api>>,
    Session(token): Session,
    Path(quiz): Path<Uuid>,
) -> Result<(StatusCode, Json<Attempt>)> {
    let mut tx = signed_in(&app, &token).await?;
    let made: Option<(Uuid,)> = sqlx::query_as(BEGIN).bind(quiz).fetch_optional(&mut *tx).await?;
    let Some((id,)) = made else {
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

const OPTIONS: &str = "SELECT cardinality(q.options) FROM quiz_attempt a
    JOIN quiz_question q ON q.quiz_id = a.quiz_id WHERE a.id = $1 AND q.id = $2";
const RESPOND: &str = "INSERT INTO quiz_response (account_id, notebook_id, quiz_id, attempt_id, question_id, choice)
    SELECT account_id, notebook_id, quiz_id, id, $2, $3 FROM quiz_attempt WHERE id = $1 ON CONFLICT DO NOTHING";

/// Records a choice, once.
async fn respond(tx: &mut Tx, attempt: Uuid, given: &Choice) -> Result<()> {
    let found = sqlx::query_as(OPTIONS).bind(attempt).bind(given.question).fetch_optional(&mut **tx).await?;
    let (options,): (i32,) = found.ok_or_else(Error::not_found)?;
    if !(0..options).contains(&given.choice) {
        return Err(Error::invalid("Choose one of the options."));
    }
    let query = sqlx::query(RESPOND).bind(attempt).bind(given.question).bind(given.choice);
    if query.execute(&mut **tx).await?.rows_affected() == 0 {
        return Err(Error::conflict("That question is already answered."));
    }
    Ok(())
}

/// Answers one question, and returns it with the key and its sources.
async fn answer(
    State(app): State<Arc<Api>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
    Body(given): Body<Choice>,
) -> Result<Json<Asked>> {
    let mut tx = signed_in(&app, &token).await?;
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
