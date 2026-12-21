//! The worker's quiz job: read the chosen material, have the model make and check the questions,
//! and save each call's as they pass, so that a job that stops resumes where it was.

use crate::store::{Jobs, PassageRow};
use crate::worker::Worker;
use serde_json::json;
use std::time::{Duration, Instant};
use yn_answers::grounding::{Doc, Passage, Place};
use yn_answers::quiz::{self, Making, Material, Question, Settings, State, Store};
use yn_core::error::{Error, Result};
use yn_core::llm::Embeddings;
use yn_core::model_client::{Model, ModelGateway};
use yn_core::parsing::Parse;
use yn_core::storage::{BlobStore, JobQueue};

const NOTHING_TO_READ: &str =
    "None of the chosen files and notes has text to ask about. Quizzes don't use what is read from pictures yet.";
const NONE_PASSED: &str = "No question from that material passed checking. Try other files or notes.";
const TOO_LATE: &str = "This quiz took too long to make. Try again later.";
fn passage((doc, note, title, location, text): PassageRow) -> Passage {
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

async fn leased<S: Jobs>(db: &S, lease: &str) -> Result<Job> {
    let found = db.quiz(lease).await?.ok_or_else(Error::lease_lost)?;
    let requested = usize::try_from(found.requested).unwrap_or_default();
    let making = Making { requested, state: found.state.unwrap_or_default(), asked: found.asked };
    let age = Duration::from_secs(u64::try_from(found.age_seconds).unwrap_or_default());
    Ok(Job { making, passages: found.passages.into_iter().map(passage).collect(), age })
}

struct Saving<'a, S> {
    db: &'a S,
    lease: &'a str,
}

impl<S: Jobs> Store for Saving<'_, S> {
    async fn save(&mut self, questions: &[Question], state: &State) -> Result<()> {
        self.db.save_quiz(self.lease, questions.iter().map(saved).collect(), state).await
    }
}

impl<S, B, Q, E, G, P> Worker<S, B, Q, E, G, P>
where
    S: Jobs,
    B: BlobStore,
    Q: JobQueue,
    E: Embeddings,
    G: ModelGateway,
    P: Parse,
{
    async fn fill(&self, lease: &str, job: Job, left: Duration) -> Result<()> {
        let model = self.model(lease);
        let budget = quiz::passage_budget(&self.limits, model.info().await?.context_size)?;
        let material = Material { passages: &job.passages, budget, expires: Instant::now() + left };
        let mut store = Saving { db: &self.db, lease };
        quiz::make(&model, &Settings::from(&self.limits), &material, job.making, &mut store).await
    }

    pub(super) async fn make_quiz(&self, lease: &str) -> Result<()> {
        let job = leased(&self.db, lease).await?;
        if job.passages.is_empty() {
            return Err(Error::invalid(NOTHING_TO_READ));
        }
        let left = Duration::from_secs(self.limits.quiz_deadline_seconds).saturating_sub(job.age);
        // Finishes the quiz with the questions saved; with none, it fails saying why.
        if left.is_zero() {
            return self.db.publish_quiz(lease, TOO_LATE).await;
        }
        self.fill(lease, job, left).await?;
        self.db.publish_quiz(lease, NONE_PASSED).await
    }
}

#[cfg(test)]
mod flow {
    use super::*;
    use crate::fake::{Claim, FakeWorker, run, worker};
    use crate::store::QuizRow;
    use uuid::Uuid;
    use yn_core::location::Location;
    use yn_core::model_client::ModelInfo;

    const QUIZ: Claim = Claim { id: Uuid::from_u128(3), note: false, quiz: true };
    const TEXT: &str = "Mitochondria release the energy stored in food.";

    /// A quiz of one question over these passages (each a note or a file), with one option each.
    fn quiz(notes: &[bool], age_seconds: i64) -> FakeWorker {
        let mut w = worker();
        w.limits.quiz_options = 1;
        let row = |(n, note): (usize, &bool)| {
            let at = sqlx::types::Json(Location::Page { page: 1 });
            (Uuid::from_u128(n as u128), *note, "Cells".to_owned(), at, TEXT.to_owned())
        };
        let passages = notes.iter().enumerate().map(row).collect();
        w.db.rows().quiz = Some(QuizRow { requested: 1, age_seconds, state: None, asked: vec![], passages });
        w.gateway.describe(Ok(ModelInfo { context_size: 100_000, vision: false }));
        w
    }

    fn answers(w: &FakeWorker) {
        let citations = serde_json::json!([{"evidence": "E1", "quote": TEXT}]);
        let question = serde_json::json!({"question": "What do mitochondria do?", "options": ["Release energy"],
            "correct": 0, "citations": citations});
        w.gateway.say(&serde_json::json!({"questions": [question]}).to_string());
        w.gateway.say(r#"{"verdicts":[{"id":"q1","correct":[0],"supported":true}]}"#);
    }

    #[tokio::test]
    async fn the_questions_that_pass_are_saved_with_where_they_come_from_and_published() {
        for note in [false, true] {
            let w = quiz(&[note], 0);
            answers(&w);
            let log = run(&w, QUIZ).await;
            let publish = format!("publish quiz: {NONE_PASSED}");
            assert_eq!(log, ["save quiz, call 0", "save quiz, call 1", publish.as_str()]);
            let rows = w.db.rows();
            let cited = &rows.questions[0]["citations"][0];
            let id = serde_json::json!(Uuid::from_u128(0));
            assert_eq!(cited[if note { "version" } else { "file" }], id);
            assert_eq!(cited[if note { "file" } else { "version" }], serde_json::Value::Null);
            assert_eq!(rows.questions[0]["text"], "What do mitochondria do?");
        }
    }

    #[tokio::test]
    async fn a_quiz_past_its_deadline_is_published_as_it_stands() {
        let age = i64::try_from(worker().limits.quiz_deadline_seconds).unwrap();
        let w = quiz(&[false], age);
        assert_eq!(run(&w, QUIZ).await, [format!("publish quiz: {TOO_LATE}")]);
        assert!(w.gateway.requests().is_empty());
    }

    #[tokio::test]
    async fn a_quiz_with_nothing_to_ask_about_fails_and_one_no_longer_held_is_left() {
        let w = quiz(&[], 0);
        assert_eq!(run(&w, QUIZ).await, [format!("fail {NOTHING_TO_READ}")]);
        let w = worker();
        assert!(run(&w, QUIZ).await.is_empty());
    }

    #[tokio::test]
    async fn a_model_that_was_never_chosen_fails_the_quiz_and_one_that_is_down_does_not() {
        let mut w = quiz(&[false], 0);
        w.gateway = Default::default();
        w.gateway.describe(Err(Error::conflict("Choose a model.")));
        assert_eq!(run(&w, QUIZ).await, ["fail Choose a model."]);
        let mut w = quiz(&[false], 0);
        w.gateway = Default::default();
        assert_eq!(run(&w, QUIZ).await, ["release waiting"]);
    }
}
