//! The worker's database in memory, and a worker made of fakes.

use crate::store::{Document, Housekeeping, JobRow, Jobs, Mark, Pending, PictureRow, QuizRow};
use crate::worker::Worker;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use uuid::Uuid;
use yn_answers::quiz::State;
use yn_core::config::Limits;
use yn_core::error::{Error, Result};
use yn_core::testkit::{FakeBlobs, FakeEmbeddings, FakeGateway, FakeParser, FakeQueue};
use yn_core::web::Shutdown;

/// A test that runs on past this many calls of the database is going round in circles. (The whole
/// module is test code; the attribute says so to scripts/checks/limits.py.)
#[cfg(test)]
const TOO_MANY_CALLS: usize = 100;

/// A job waiting to be claimed.
#[derive(Clone, Copy, Default)]
pub struct Claim {
    pub id: Uuid,
    pub note: bool,
    pub quiz: bool,
}

#[derive(Default)]
pub struct Picture {
    pub id: Uuid,
    pub media_type: String,
    pub state: String,
    pub timeouts: i32,
    pub refusals: i32,
}

#[derive(Default)]
pub struct Rows {
    /// Every claim and write, in order.
    pub log: Vec<String>,
    calls: usize,
    pub claims: VecDeque<Claim>,
    claimed: Claim,
    failures: VecDeque<(&'static str, Error)>,
    /// An operation that never comes back.
    pub hang: Option<&'static str>,
    pub parsed: bool,
    pub body: String,
    pub media_type: String,
    pub document: Option<Document>,
    /// How many stored pictures are still off limits to removal, if not all of them.
    pub kept: Option<u64>,
    /// Passages with no vector yet, and those given one.
    pub unembedded: VecDeque<(Uuid, String)>,
    pub vectors: Vec<(Uuid, String)>,
    pub passages: usize,
    pub pictures: Vec<Picture>,
    pub page_text: String,
    pub picture_passages: Vec<(String, &'static str)>,
    pub notice: Option<String>,
    pub quiz: Option<QuizRow>,
    pub questions: Vec<serde_json::Value>,
    pub gone: Vec<Uuid>,
    pub waiting: Vec<Uuid>,
}

/// A clone shares its rows.
#[derive(Clone, Default)]
pub struct Db(Arc<Mutex<Rows>>);

impl Db {
    pub fn rows(&self) -> MutexGuard<'_, Rows> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn log(&self) -> Vec<String> {
        self.rows().log.clone()
    }

    /// Makes the next call of `operation` fail.
    pub fn fail_next(&self, operation: &'static str, error: Error) {
        self.rows().failures.push_back((operation, error));
    }

    pub fn picture(&self, id: u128, state: &str) {
        let (id, media_type, state) = (Uuid::from_u128(id), "image/png".to_owned(), state.to_owned());
        self.rows().pictures.push(Picture { id, media_type, state, ..Picture::default() });
    }

    /// The states of the pictures, in order.
    pub fn states(&self) -> Vec<String> {
        self.rows().pictures.iter().map(|p| p.state.clone()).collect()
    }

    async fn call(&self, operation: &'static str, line: Option<String>) -> Result<()> {
        let hang = {
            let mut rows = self.rows();
            rows.calls += 1;
            assert!(rows.calls < TOO_MANY_CALLS, "going round in circles: {:?}", rows.log);
            rows.log.extend(line);
            if let Some(at) = rows.failures.iter().position(|(o, _)| *o == operation) {
                return Err(rows.failures.remove(at).unwrap().1);
            }
            rows.hang == Some(operation)
        };
        if hang {
            std::future::pending::<()>().await;
        }
        Ok(())
    }

    async fn wrote(&self, operation: &'static str, line: impl Into<String>) -> Result<()> {
        self.call(operation, Some(line.into())).await
    }

    fn with_picture<T>(&self, id: Uuid, change: impl FnOnce(&mut Picture) -> T) -> T {
        change(self.rows().pictures.iter_mut().find(|p| p.id == id).expect("a picture"))
    }
}

fn saved_picture(row: &PictureRow) -> Picture {
    let media_type = row.media_type.clone().unwrap_or_default();
    Picture { id: row.id, media_type, state: row.state.to_owned(), ..Picture::default() }
}

impl Jobs for Db {
    async fn claim(&self, quizzes: Option<bool>) -> Result<Option<(String, Uuid)>> {
        let kind = quizzes.map_or("any", |q| if q { "quiz" } else { "upload" });
        self.wrote("claim", format!("claim {kind}")).await?;
        let mut rows = self.rows();
        let at = rows.claims.iter().position(|c| quizzes.is_none_or(|q| q == c.quiz));
        let Some(claim) = at.and_then(|at| rows.claims.remove(at)) else {
            return Ok(None);
        };
        rows.claimed = claim;
        Ok(Some(("lease".to_owned(), claim.id)))
    }

    async fn job(&self, lease: &str, job: Uuid) -> Result<JobRow> {
        assert_eq!((lease, job), ("lease", self.rows().claimed.id));
        self.call("job", None).await?;
        let Claim { id, note, quiz } = self.rows().claimed;
        Ok(JobRow { id, note, quiz, request_id: "request".to_owned() })
    }

    async fn renew(&self, _lease: &str) -> Result<()> {
        self.wrote("renew", "renew").await
    }

    async fn release(&self, _lease: &str, why: &str) -> Result<()> {
        self.wrote("release", format!("release {why}")).await
    }

    async fn release_until(&self, _lease: &str, at: &str, quiz_seconds: i64) -> Result<()> {
        self.wrote("release_until", format!("release until {at} {quiz_seconds}")).await
    }

    async fn fail(&self, _lease: &str, reason: &str) -> Result<()> {
        self.wrote("fail", format!("fail {reason}")).await
    }

    async fn start(&self, _lease: &str) -> Result<()> {
        self.wrote("start", "start").await
    }

    async fn publish_text(&self, _lease: &str) -> Result<()> {
        self.wrote("publish_text", "publish text").await
    }

    async fn publish(&self, _lease: &str) -> Result<()> {
        self.wrote("publish", "publish").await
    }

    async fn parsed(&self, _lease: &str, _subject: Uuid) -> Result<bool> {
        self.call("parsed", None).await?;
        Ok(self.rows().parsed)
    }

    async fn note_body(&self, _lease: &str, _version: Uuid) -> Result<String> {
        self.call("note_body", None).await?;
        Ok(self.rows().body.clone())
    }

    async fn media_type(&self, _lease: &str, _source: Uuid) -> Result<String> {
        self.call("media_type", None).await?;
        Ok(self.rows().media_type.clone())
    }

    async fn queue_pictures(&self, _lease: &str, ids: &[Uuid], seconds: i32) -> Result<()> {
        self.wrote("queue_pictures", format!("queue {} pictures for {seconds}", ids.len())).await
    }

    async fn save<F>(&self, _lease: &str, document: &Document, kept: F) -> Result<()>
    where
        F: FnOnce(u64) -> Result<()> + Send,
    {
        self.call("save", None).await?;
        let mut rows = self.rows();
        kept(rows.kept.unwrap_or(document.stored.len() as u64))?;
        rows.log.push("save".to_owned());
        for chunk in document.units.iter().flat_map(|u| &u.passages) {
            rows.unembedded.push_back((Uuid::from_u128(chunk.seq as u128), chunk.body.clone()));
            rows.passages += 1;
        }
        rows.pictures = document.pictures.iter().map(saved_picture).collect();
        rows.document = Some(document.clone());
        Ok(())
    }

    async fn unembedded(&self, _lease: &str, _subject: Uuid, limit: i64) -> Result<Vec<(Uuid, String)>> {
        self.call("unembedded", None).await?;
        Ok(self.rows().unembedded.iter().take(limit as usize).cloned().collect())
    }

    async fn save_vectors(&self, _lease: &str, _subject: Uuid, model: &str, vectors: &[(Uuid, String)]) -> Result<()> {
        self.wrote("save_vectors", format!("{} vectors by {model}", vectors.len())).await?;
        let mut rows = self.rows();
        rows.unembedded.retain(|(id, _)| !vectors.iter().any(|(done, _)| done == id));
        rows.vectors.extend_from_slice(vectors);
        Ok(())
    }

    async fn pending_pictures(&self, _lease: &str, _source: Uuid) -> Result<Vec<Pending>> {
        self.call("pending_pictures", None).await?;
        let rows = self.rows();
        let pending = rows.pictures.iter().filter(|p| p.state == "pending");
        Ok(pending.map(|p| Pending { id: p.id, media_type: p.media_type.clone() }).collect())
    }

    async fn count_refusal(&self, _lease: &str, picture: Uuid) -> Result<i32> {
        self.wrote("count_refusal", format!("refused {}", picture.as_u128())).await?;
        Ok(self.with_picture(picture, |p| {
            p.refusals += 1;
            p.refusals
        }))
    }

    async fn count_timeout(&self, _lease: &str, picture: Uuid) -> Result<i32> {
        self.wrote("count_timeout", format!("timed out {}", picture.as_u128())).await?;
        Ok(self.with_picture(picture, |p| {
            p.timeouts += 1;
            p.timeouts
        }))
    }

    async fn progress(&self, _lease: &str, _source: Uuid, timeouts: i32) -> Result<(i64, i64)> {
        self.call("progress", None).await?;
        let rows = self.rows();
        let read = rows.pictures.iter().filter(|p| p.state == "read").count();
        let slow = rows.pictures.iter().filter(|p| p.state == "unread" && p.timeouts >= timeouts).count();
        Ok((read as i64, slow as i64))
    }

    async fn keep_picture<F>(&self, _lease: &str, mark: Mark<'_>, split: Option<F>) -> Result<()>
    where
        F: FnOnce(&str) -> Vec<(String, &'static str)> + Send,
    {
        self.wrote("keep_picture", format!("{} {}", mark.state, mark.picture.as_u128())).await?;
        if let Some(split) = split {
            let layer = self.rows().page_text.clone();
            let passages = split(&layer);
            self.rows().passages += passages.len();
            self.rows().picture_passages.extend(passages);
        }
        self.with_picture(mark.picture, |p| p.state = mark.state.to_owned());
        self.rows().notice = None;
        Ok(())
    }

    async fn set_notice(&self, _lease: &str, _source: Uuid, notice: Option<&str>) -> Result<()> {
        self.wrote("set_notice", "notice").await?;
        self.rows().notice = notice.map(str::to_owned);
        Ok(())
    }

    async fn leave_unread(&self, _lease: &str, _source: Uuid) -> Result<()> {
        self.wrote("leave_unread", "leave unread").await?;
        for picture in self.rows().pictures.iter_mut().filter(|p| p.state == "pending") {
            picture.state = "unread".to_owned();
        }
        Ok(())
    }

    async fn pictured(&self, _lease: &str, _source: Uuid) -> Result<(i64, i64, bool)> {
        self.call("pictured", None).await?;
        let rows = self.rows();
        let unread = rows.pictures.iter().filter(|p| p.state == "unread").count();
        Ok((rows.pictures.len() as i64, unread as i64, rows.passages > 0))
    }

    async fn quiz(&self, _lease: &str) -> Result<Option<QuizRow>> {
        self.call("quiz", None).await?;
        Ok(self.rows().quiz.take())
    }

    async fn save_quiz(&self, _lease: &str, questions: Vec<serde_json::Value>, state: &State) -> Result<()> {
        self.wrote("save_quiz", format!("save quiz, call {}", state.next)).await?;
        self.rows().questions.extend(questions);
        Ok(())
    }

    async fn publish_quiz(&self, _lease: &str, none: &str) -> Result<()> {
        self.wrote("publish_quiz", format!("publish quiz: {none}")).await
    }
}

impl Housekeeping for Db {
    async fn sweep(&self) -> Result<()> {
        self.wrote("sweep", "sweep").await
    }

    async fn files_to_remove(&self) -> Result<Vec<Uuid>> {
        self.call("files_to_remove", None).await?;
        Ok(self.rows().gone.clone())
    }

    async fn forget_file(&self, id: Uuid) -> Result<()> {
        self.wrote("forget_file", format!("forget {}", id.as_u128())).await
    }

    async fn waiting_jobs(&self) -> Result<Vec<Uuid>> {
        self.call("waiting_jobs", None).await?;
        Ok(self.rows().waiting.clone())
    }
}

pub type FakeWorker = Worker<Db, FakeBlobs, FakeQueue, FakeEmbeddings, FakeGateway, FakeParser>;

pub fn worker() -> FakeWorker {
    Worker {
        db: Db::default(),
        blobs: FakeBlobs::default(),
        queue: FakeQueue::default(),
        embedder: FakeEmbeddings::default(),
        parser: FakeParser::default(),
        gateway: FakeGateway::default(),
        limits: Limits::defaults().unwrap(),
    }
}

/// Claims and runs the one job waiting, and says what the database was told.
pub async fn run(worker: &FakeWorker, job: Claim) -> Vec<String> {
    worker.db.rows().claims.push_back(job);
    let (_keep, stop) = Shutdown::manual();
    assert!(worker.run_one(&stop).await.unwrap());
    worker.db.log().split_off(1)
}
