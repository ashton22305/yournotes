//! The worker's quiz job: read the chosen material, have the model make and check the questions,
//! and publish what passed.

use super::worker::Worker;
use crate::db;
use crate::error::{Error, Result};
use crate::grounding::{Doc, Passage, Place};
use crate::location::Location;
use crate::quiz::{self, Material, Question, Settings};
use serde_json::json;
use uuid::Uuid;

const PASSAGES: &str = "SELECT doc, note, title, location, body FROM quiz_passages()";
const NOTHING_TO_READ: &str = "None of the chosen files and notes has text to ask about.";
const NONE_PASSED: &str = "No question from that material passed checking. Try other files or notes.";

type Row = (Uuid, bool, String, sqlx::types::Json<Location>, String);

fn passage((doc, note, title, location, text): Row) -> Passage {
    let doc = if note { Doc::Note(doc) } else { Doc::File(doc) };
    Passage { doc, title, location: location.0, text }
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

/// How many questions were asked for, and the passages to make them from.
async fn chosen(db: &sqlx::PgPool, lease: &str) -> Result<(usize, Vec<Passage>)> {
    let mut tx = db::as_lease(db, lease).await?;
    let (count,): (Option<i32>,) = sqlx::query_as("SELECT quiz_requested()").fetch_one(&mut *tx).await?;
    let rows: Vec<Row> = sqlx::query_as(PASSAGES).fetch_all(&mut *tx).await?;
    let count = count.and_then(|n| usize::try_from(n).ok()).ok_or_else(Error::lease_lost)?;
    Ok((count, rows.into_iter().map(passage).collect()))
}

impl Worker {
    async fn questions(&self, lease: &str, count: usize, passages: &[Passage]) -> Result<Vec<Question>> {
        let model = self.model(lease);
        let budget = quiz::passage_budget(&self.limits, model.info().await?.context_size)?;
        let material = Material { passages, budget };
        let mut questions = quiz::make(&model, &Settings::from(&self.limits), &material, count).await?;
        questions.iter_mut().try_for_each(quiz::shuffle)?;
        Ok(questions)
    }

    pub(super) async fn make_quiz(&self, lease: &str) -> Result<()> {
        let (count, passages) = chosen(&self.db, lease).await?;
        if passages.is_empty() {
            return Err(Error::invalid(NOTHING_TO_READ));
        }
        let questions = self.questions(lease, count, &passages).await?;
        let mut tx = db::as_lease(&self.db, lease).await?;
        let publish = sqlx::query("SELECT quiz_publish($1, $2)");
        let rows: Vec<_> = questions.iter().map(saved).collect();
        publish.bind(sqlx::types::Json(rows)).bind(NONE_PASSED).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
}
