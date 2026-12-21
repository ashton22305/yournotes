//! The worker's quiz job: read the chosen material, have the model make and check the questions,
//! and save each call's as they pass, so that a job that stops resumes where it was.

use crate::worker::Worker;
use serde_json::json;
use std::time::{Duration, Instant};
use uuid::Uuid;
use yn_answers::grounding::{Doc, Passage, Place};
use yn_answers::quiz::{self, Making, Material, Question, Settings, State, Store};
use yn_core::db;
use yn_core::error::{Error, Result};
use yn_core::location::Location;
use yn_core::model_client::Model;

const PASSAGES: &str = "SELECT doc, note, title, location, body FROM quiz_passages()";
const NOTHING_TO_READ: &str =
    "None of the chosen files and notes has text to ask about. Quizzes don't use what is read from pictures yet.";
const NONE_PASSED: &str = "No question from that material passed checking. Try other files or notes.";
const TOO_LATE: &str = "This quiz took too long to make. Try again later.";
const SAVE: &str = "SELECT quiz_save($1, $2)";

type Row = (Uuid, bool, String, sqlx::types::Json<Location>, String);

/// Requested, age in seconds, how far it has got.
type Progress = (i32, i64, Option<sqlx::types::Json<State>>);

fn passage((doc, note, title, location, text): Row) -> Passage {
    let doc = if note { Doc::Note(doc) } else { Doc::File(doc) };
    // A quiz's passages are the material's own words, checked without pictures.
    Passage { doc, title, location: location.0, text, picture: None, transcribed: false }
}

/// A citation as `quiz_publish` takes it.
fn cited(place: &Place) -> serde_json::Value {
    let (file, version) = match place.doc {
        Doc::File(id) => (Some(id), None),
        Doc::Note(id) => (None, Some(id)),
    };
    json!({"file": file, "version": version, "location": place.location})
}

fn saved(q: &Question) -> serde_json::Value {
    let citations: Vec<_> = q.citations.iter().map(cited).collect();
    json!({"text": q.text, "options": q.options, "correct": q.correct, "citations": citations})
}

/// A leased quiz as it stands.
struct Job {
    making: Making,
    passages: Vec<Passage>,
    age: Duration,
}

async fn leased(db: &sqlx::PgPool, lease: &str) -> Result<Job> {
    let mut tx = db::as_lease(db, lease).await?;
    let found: Option<Progress> = sqlx::query_as("SELECT * FROM quiz_state()").fetch_optional(&mut *tx).await?;
    let (requested, age, progress) = found.ok_or_else(Error::lease_lost)?;
    let asked: Vec<(String,)> = sqlx::query_as("SELECT quiz_asked()").fetch_all(&mut *tx).await?;
    let rows: Vec<Row> = sqlx::query_as(PASSAGES).fetch_all(&mut *tx).await?;
    let state = progress.map(|p| p.0).unwrap_or_default();
    let asked = asked.into_iter().map(|(text,)| text).collect();
    let requested = usize::try_from(requested).unwrap_or_default();
    let making = Making { requested, state, asked };
    let age = Duration::from_secs(u64::try_from(age).unwrap_or_default());
    Ok(Job { making, passages: rows.into_iter().map(passage).collect(), age })
}

struct Saving<'a> {
    db: &'a sqlx::PgPool,
    lease: &'a str,
}

impl Store for Saving<'_> {
    async fn save(&mut self, questions: &[Question], state: &State) -> Result<()> {
        let mut tx = db::as_lease(self.db, self.lease).await?;
        let rows: Vec<_> = questions.iter().map(saved).collect();
        let query = sqlx::query(SAVE).bind(sqlx::types::Json(rows)).bind(sqlx::types::Json(state));
        query.execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
}

impl Worker {
    async fn fill(&self, lease: &str, job: Job, left: Duration) -> Result<()> {
        let model = self.model(lease);
        let budget = quiz::passage_budget(&self.limits, model.info().await?.context_size)?;
        let material = Material { passages: &job.passages, budget, expires: Instant::now() + left };
        let mut store = Saving { db: &self.db, lease };
        quiz::make(&model, &Settings::from(&self.limits), &material, job.making, &mut store).await
    }

    /// Finishes the quiz with the questions saved; with none, it fails saying `why`.
    async fn publish(&self, lease: &str, why: &str) -> Result<()> {
        let mut tx = db::as_lease(&self.db, lease).await?;
        sqlx::query("SELECT quiz_publish($1)").bind(why).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn make_quiz(&self, lease: &str) -> Result<()> {
        let job = leased(&self.db, lease).await?;
        if job.passages.is_empty() {
            return Err(Error::invalid(NOTHING_TO_READ));
        }
        let left = Duration::from_secs(self.limits.quiz_deadline_seconds).saturating_sub(job.age);
        if left.is_zero() {
            return self.publish(lease, TOO_LATE).await;
        }
        self.fill(lease, job, left).await?;
        self.publish(lease, NONE_PASSED).await
    }
}
