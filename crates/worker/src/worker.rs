//! Turns uploaded files and saved notes into searchable text. It reaches only the file or note
//! version named by the job it holds.

use crate::store::{ChunkRow, Document, Jobs, PictureRow, SegmentRow, UnitRows};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use bytes::Bytes;
use sqlx::PgPool;
use std::time::Duration;
use uuid::Uuid;
use yn_core::config::Limits;
use yn_core::error::{Code, Dependency, Error, Result};
use yn_core::llm::{Embedder, Embeddings, GAVE_WAY, TIMED_OUT, vector_text};
use yn_core::location::Unit;
use yn_core::log::{job as log_job, job_error as log_error};
use yn_core::model_client::{GatewayClient, ModelGateway};
use yn_core::parsing::{self, Parse, ParserClient};
use yn_core::storage::{BlobStore, Blobs, JobQueue, Queue};
use yn_core::web::Shutdown;

/// The services default to the real ones; tests put fakes in their place.
pub struct Worker<S = PgPool, B = Blobs, Q = Queue, E = Embedder, G = GatewayClient, P = ParserClient> {
    pub db: S,
    pub blobs: B,
    pub queue: Q,
    pub embedder: E,
    pub parser: P,
    pub gateway: G,
    pub limits: Limits,
}

/// How long the worker waits for the parser: a little longer than it reads and then draws.
pub fn parse_timeout(limits: &Limits) -> Duration {
    Duration::from_secs(limits.parse_seconds + limits.render_seconds + limits.parser_grace_seconds)
}

/// How long the worker waits for the gateway: for a free slot, then the model call itself.
pub fn job_call_timeout(limits: &Limits) -> Duration {
    Duration::from_secs(limits.job_model_call_seconds + limits.model_wait_seconds)
}

pub fn renew_every(limits: &Limits) -> Duration {
    Duration::from_secs(limits.job_renew_seconds)
}

/// What a job reads: an uploaded file, or a version of a note. Or the quiz it makes.
#[derive(Clone, Copy)]
struct Subject {
    id: Uuid,
    note: bool,
    quiz: bool,
}

/// The id under the name logs give its kind.
impl From<Subject> for (&'static str, Uuid) {
    fn from(subject: Subject) -> Self {
        let name = match (subject.note, subject.quiz) {
            (true, _) => "note_version_id",
            (_, true) => "quiz_id",
            _ => "file_id",
        };
        (name, subject.id)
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
    /// Claims and runs one job. False when there is nothing to do.
    pub async fn run_one(&self, stop: &Shutdown) -> Result<bool> {
        self.run_next(None, stop).await
    }

    /// As `run_one`, taking only quizzes or only files and notes when `quizzes` says which.
    async fn run_next(&self, quizzes: Option<bool>, stop: &Shutdown) -> Result<bool> {
        let Some((lease, job)) = self.db.claim(quizzes).await? else {
            return Ok(false);
        };
        let found = self.db.job(&lease, job).await?;
        let (subject, request_id) = (Subject { id: found.id, note: found.note, quiz: found.quiz }, found.request_id);
        yn_core::log::REQUEST_ID.scope(request_id, self.run(&lease, job, subject, stop)).await;
        Ok(true)
    }

    /// The model the leased job was queued with, through the gateway, within its owner's limits.
    pub fn model(&self, lease: &str) -> G::Model {
        self.gateway.for_job(lease, job_call_timeout(&self.limits))
    }

    async fn run(&self, lease: &str, job: Uuid, subject: Subject, stop: &Shutdown) {
        log_job("job_started", subject, job, None);
        let Some(result) = self.supervised(lease, subject, stop).await else {
            return log_job("job_released", subject, job, None);
        };
        match result {
            Ok(()) => log_job("job_done", subject, job, None),
            Err(outcome) => {
                if !outcome.detail.is_empty() {
                    log_error(subject, &outcome.detail);
                }
                let code = self.settle(lease, &outcome).await;
                log_job("job_stopped", subject, job, Some(code));
            }
        }
    }

    /// Runs the job while its lease is kept. None when told to stop, with the job released.
    async fn supervised(&self, lease: &str, subject: Subject, stop: &Shutdown) -> Option<Result<()>> {
        let result = tokio::select! {
            r = self.work(lease, subject) => r,
            () = self.keep_lease(lease) => Err(Error::lease_lost()),
            () = stop.wait() => {
                self.db.release(lease, "shutdown").await.ok();
                return None;
            }
        };
        Some(result)
    }

    async fn work(&self, lease: &str, subject: Subject) -> Result<()> {
        if !subject.quiz {
            return self.ingest(lease, subject).await;
        }
        // A model that is gone or was never chosen will not come back for this quiz.
        self.make_quiz(lease).await.map_err(|e| match e.code {
            Code::Conflict => Error::invalid(e.message),
            _ => e,
        })
    }

    async fn keep_lease(&self, lease: &str) {
        loop {
            tokio::time::sleep(renew_every(&self.limits)).await;
            let renewed = self.db.renew(lease).await;
            if renewed.is_err_and(|e| e.code == Code::LeaseLost) {
                return;
            }
        }
    }

    /// Records how a job ended, and the code to log for it.
    async fn settle(&self, lease: &str, outcome: &Error) -> Code {
        let settled = match outcome.code {
            Code::LeaseLost => Ok(()), // Someone else's now; write nothing.
            // About the file: final, in the student's words.
            Code::Invalid => self.db.fail(lease, &outcome.message).await,
            // A call that was sent and ran out of time may have been paid for, so it is counted:
            // material a model cannot get through in time is not tried for ever.
            Code::Unavailable if outcome.message == TIMED_OUT => self.db.release(lease, "failed").await,
            // Back soon, and no longer a wait each time.
            Code::Unavailable if outcome.message == GAVE_WAY => self.db.release(lease, "yield").await,
            // An offline dependency never fails the job, nor does its owner's limit running out, which
            // is not asked about again before the time it gave.
            Code::RateLimited if outcome.retry_at.is_some() => self.wait_until(lease, outcome).await,
            Code::Unavailable | Code::RateLimited => self.db.release(lease, "waiting").await,
            _ => self.db.release(lease, "failed").await,
        };
        settled.err().map_or(outcome.code, |e| e.code)
    }

    async fn wait_until(&self, lease: &str, limit: &Error) -> Result<()> {
        let at = limit.retry_at.as_deref().unwrap_or_default();
        self.db.release_until(lease, at, self.limits.quiz_deadline_seconds as i64).await
    }

    async fn ingest(&self, lease: &str, subject: Subject) -> Result<()> {
        self.db.start(lease).await?;
        // Parsing is redone only if its result was not saved.
        if !self.db.parsed(lease, subject.id).await? {
            let units = self.read(lease, subject).await?;
            let pictures = self.store_pictures(lease, &units).await?;
            self.save(lease, subject, &units, &pictures).await?;
        }
        self.embed_remaining(lease, subject.id).await?;
        if !subject.note && !self.read_pictures(lease, subject.id).await? {
            // A share of a file's pictures is read in each turn, so other jobs are not kept waiting.
            return self.db.release(lease, "turn").await;
        }
        self.db.publish(lease).await
    }

    async fn read(&self, lease: &str, subject: Subject) -> Result<parsing::Parsed> {
        if subject.note {
            return self.read_note(lease, subject.id).await;
        }
        self.read_file(lease, subject.id).await
    }

    async fn read_note(&self, lease: &str, version: Uuid) -> Result<parsing::Parsed> {
        let body = self.db.note_body(lease, version).await?;
        let units = yn_core::units::markdown(&body, self.limits.max_heading_chars);
        Ok(parsing::Parsed { producer: "note".into(), units, media_type: None, pictures: vec![] })
    }

    async fn read_file(&self, lease: &str, source: Uuid) -> Result<parsing::Parsed> {
        let media_type = self.db.media_type(lease, source).await?;
        let stored = self.blobs.get(&source.to_string()).await?;
        let file = stored.bytes().await.map_err(|_| Error::unavailable(Dependency::FileStore))?;
        let parsed = self.parser.parse(&media_type, file.to_vec(), parse_timeout(&self.limits)).await?;
        if parsed.pictures.is_empty() && parsed.units.iter().all(|u| u.text.trim().is_empty()) {
            return Err(Error::invalid("No text was found in this file."));
        }
        Ok(parsed)
    }

    /// Each drawn picture goes to the file store under a new id, queued for removal until the
    /// transaction that records it.
    async fn store_pictures(&self, lease: &str, parsed: &parsing::Parsed) -> Result<Vec<Stored>> {
        let stored: Vec<Stored> = parsed.pictures.iter().map(Stored::new).collect::<Result<_>>()?;
        let ids = uploaded(&stored);
        if ids.is_empty() {
            return Ok(stored);
        }
        self.db.queue_pictures(lease, &ids, self.limits.picture_store_seconds).await?;
        for one in &stored {
            if let Some(bytes) = &one.bytes {
                self.blobs.put(&one.id.to_string(), bytes.clone()).await?;
            }
        }
        Ok(stored)
    }

    /// Takes the pictures now recorded off the removal queue. One already taken for removal was
    /// stored too slowly: the attempt fails, and another stores them again.
    async fn save(&self, lease: &str, subject: Subject, parsed: &parsing::Parsed, pictures: &[Stored]) -> Result<()> {
        let document = self.document(subject, parsed, pictures)?;
        let expected = document.stored.len() as u64;
        let kept = move |kept| {
            if kept == expected { Ok(()) } else { Err(Error::internal("storing pictures took too long")) }
        };
        self.db.save(lease, &document, kept).await
    }

    /// A file's units and the passages of each, or a note's passages alone.
    fn document(&self, subject: Subject, parsed: &parsing::Parsed, pictures: &[Stored]) -> Result<Document> {
        let mut seq = 0i32;
        let mut units = Vec::new();
        for (number, unit) in (1..).zip(&parsed.units) {
            let segment = (!subject.note).then(|| segment(number, unit, &parsed.producer));
            let passages = self.passages(subject, seq, unit);
            seq += passages.len() as i32;
            units.push(UnitRows { segment, passages });
        }
        Ok(Document {
            subject: subject.id,
            units,
            pictures: picture_rows(parsed, pictures)?,
            stored: uploaded(pictures),
            pages: (!subject.note).then(|| (parsed.units.len() as i32, parsed.media_type.clone())),
            passages: seq,
        })
    }

    /// The unit's passages, numbered from `first`.
    fn passages(&self, subject: Subject, first: i32, unit: &Unit) -> Vec<ChunkRow> {
        let (target, max) = (self.limits.chunk_target_tokens, self.limits.chunk_max_tokens);
        let (file, version) = if subject.note { (None, Some(subject.id)) } else { (Some(subject.id), None) };
        let row = |(seq, body): (i32, &str)| {
            // A passage is an exact slice of its unit.
            let start = body.as_ptr() as usize - unit.text.as_ptr() as usize;
            let location = unit.location.narrowed(&unit.text, start, body.len());
            ChunkRow { file, version, seq, location, body: body.to_owned() }
        };
        (first..).zip(yn_core::chunking::chunk(&unit.text, target, max)).map(row).collect()
    }

    /// Only the chunks that have no vector, so a restart resumes where it stopped.
    pub(super) async fn embed_remaining(&self, lease: &str, source: Uuid) -> Result<()> {
        loop {
            let batch = self.db.unembedded(lease, source, self.limits.embed_batch).await?;
            if batch.is_empty() {
                return Ok(());
            }
            let prefix = &self.limits.embed_document_prefix;
            let inputs: Vec<String> = batch.iter().map(|(_, body)| format!("{prefix}{body}")).collect();
            let timeout = Duration::from_secs(self.limits.embed_batch_seconds);
            let vectors = self.embedder.embed(&inputs, timeout).await?;
            let rows: Vec<_> = batch.iter().zip(&vectors).map(|((id, _), v)| (*id, vector_text(v))).collect();
            self.db.save_vectors(lease, source, self.embedder.model(), &rows).await?;
        }
    }

    /// Woken by queue messages, but what to do always comes from the database. With `drain`, runs
    /// until there is nothing left and returns (a job started by the queue, as on Azure). Quizzes are
    /// made beside files and notes, so that a long one holds no upload back.
    pub async fn run_forever(&self, drain: bool, stop: Shutdown) {
        tokio::join!(self.serve(false, drain, &stop), self.serve(true, drain, &stop));
        // Draining, one loop may have taken the message that woke the other after it had left.
        self.run_all(false, &stop).await;
        self.run_all(true, &stop).await;
    }

    async fn serve(&self, quizzes: bool, drain: bool, stop: &Shutdown) {
        while !stop.requested() {
            let Some(woken) = self.next_message(stop).await else {
                return;
            };
            self.run_all(quizzes, stop).await;
            if woken {
                continue;
            }
            if drain {
                return;
            }
            self.idle(stop).await;
        }
    }

    /// Takes one message off the queue. None when told to stop; otherwise whether there was one.
    async fn next_message(&self, stop: &Shutdown) -> Option<bool> {
        let received = tokio::select! {
            r = self.queue.receive(self.limits.queue_hide_seconds) => r,
            () = stop.wait() => return None,
        };
        let message = received.unwrap_or_else(|e| {
            yn_core::log::error("queue_unavailable", serde_json::json!({"detail": e.detail}));
            None
        });
        if let Some(message) = &message {
            self.queue.delete(message).await.ok();
        }
        Some(message.is_some())
    }

    /// Runs jobs until there are none.
    async fn run_all(&self, quizzes: bool, stop: &Shutdown) {
        while !stop.requested() {
            match self.run_next(Some(quizzes), stop).await {
                Ok(true) => {}
                Ok(false) => break,
                Err(e) => {
                    yn_core::log::error("claim_failed", serde_json::json!({"error_code": e.code, "detail": e.detail}));
                    break;
                }
            }
        }
    }

    async fn idle(&self, stop: &Shutdown) {
        tokio::select! {
            () = tokio::time::sleep(Duration::from_secs(self.limits.worker_idle_seconds)) => {}
            () = stop.wait() => {}
        }
    }
}

/// A picture to be recorded: its bytes, if it was drawn, are in the file store under its id.
struct Stored {
    id: Uuid,
    unit: u32,
    bytes: Option<Bytes>,
}

impl Stored {
    fn new(picture: &parsing::Picture) -> Result<Self> {
        let bytes = BASE64.decode(&picture.data).map_err(|_| Error::internal("unreadable picture"))?;
        let bytes = (!bytes.is_empty()).then(|| Bytes::from(bytes));
        Ok(Self { id: Uuid::new_v4(), unit: picture.unit, bytes })
    }
}

fn uploaded(stored: &[Stored]) -> Vec<Uuid> {
    stored.iter().filter(|s| s.bytes.is_some()).map(|s| s.id).collect()
}

fn segment(number: i32, unit: &Unit, producer: &str) -> SegmentRow {
    let method = if unit.flagged { "flagged" } else { "text" };
    let (location, body) = (unit.location.clone(), unit.text.clone());
    SegmentRow { number, location, method, producer: producer.to_owned(), body }
}

/// `pictures` are those of `parsed`, in its order. One that was never drawn is recorded as unread.
fn picture_rows(parsed: &parsing::Parsed, pictures: &[Stored]) -> Result<Vec<PictureRow>> {
    let row = |(stored, picture): (&Stored, &parsing::Picture)| {
        let at = (stored.unit as usize).checked_sub(1).and_then(|n| parsed.units.get(n));
        let unit = at.ok_or_else(|| Error::internal("a picture of no unit"))?;
        let size = stored.bytes.as_ref().map(|b| b.len() as i64);
        let media_type = size.map(|_| picture.media_type.clone());
        let state = if size.is_some() { "pending" } else { "unread" };
        let location = unit.location.clone();
        Ok(PictureRow { id: stored.id, unit: stored.unit as i32, location, media_type, size, state })
    };
    pictures.iter().zip(&parsed.pictures).map(row).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_worker_waits_for_the_parser_a_little_longer_than_the_parser_runs() {
        let limits = Limits::defaults().unwrap();
        let parse = parse_timeout(&limits);
        assert_eq!(
            parse,
            Duration::from_secs(limits.parse_seconds + limits.render_seconds + limits.parser_grace_seconds)
        );
        assert!(parse > Duration::from_secs(limits.parse_seconds + limits.render_seconds));
        assert_eq!(renew_every(&limits), Duration::from_secs(limits.job_renew_seconds));
        let call = limits.job_model_call_seconds + limits.model_wait_seconds;
        assert_eq!(job_call_timeout(&limits), Duration::from_secs(call));
    }

    #[test]
    fn logs_name_what_a_job_is_about() {
        let id = Uuid::from_u128(1);
        for (note, quiz, name) in
            [(false, false, "file_id"), (true, false, "note_version_id"), (false, true, "quiz_id")]
        {
            assert_eq!(<(&str, Uuid)>::from(Subject { id, note, quiz }), (name, id));
        }
    }
}

#[cfg(test)]
mod jobs {
    use super::*;
    use crate::fake::{Claim, FakeWorker, run, worker};
    use yn_core::location::Location;
    use yn_core::testkit::{Asker, Read};

    const NOTE: Claim = Claim { id: Uuid::from_u128(7), note: true, quiz: false };
    const FILE: Claim = Claim { id: Uuid::from_u128(8), note: false, quiz: false };

    fn unit(page: u32, text: &str, flagged: bool) -> Unit {
        Unit { location: Location::Page { page }, text: text.into(), flagged }
    }

    fn picture(unit: u32, data: &str) -> parsing::Picture {
        parsing::Picture { unit, media_type: "image/png".into(), data: data.into() }
    }

    /// A worker whose one file the parser reads as this.
    fn parsing_to(units: Vec<Unit>, pictures: Vec<parsing::Picture>) -> FakeWorker {
        let w = worker();
        w.db.rows().media_type = "application/pdf".into();
        w.blobs.hold(&FILE.id.to_string(), "file");
        let media_type = Some("application/x-pdf".into());
        w.parser.answer(Ok(parsing::Parsed { producer: "p".into(), units, media_type, pictures }));
        w
    }

    #[tokio::test]
    async fn with_nothing_to_claim_nothing_is_run() {
        let w = worker();
        let (_keep, stop) = Shutdown::manual();
        assert!(!w.run_one(&stop).await.unwrap());
        assert_eq!(w.db.log(), ["claim any"]);
    }

    #[tokio::test]
    async fn a_note_is_cut_into_passages_of_its_version_embedded_and_published() {
        let mut w = worker();
        w.limits.embed_batch = 1;
        w.db.rows().body = "# One\n\nfirst\n\n# Two\n\nsecond".into();
        let log = run(&w, NOTE).await;
        assert_eq!(log, ["start", "save", "1 vectors by fake-embedding", "1 vectors by fake-embedding", "publish"]);
        let rows = w.db.rows();
        let document = rows.document.as_ref().unwrap();
        assert_eq!((document.subject, document.passages, document.pages.clone()), (NOTE.id, 2, None));
        assert!(document.units.iter().all(|u| u.segment.is_none()));
        let chunks: Vec<_> = document.units.iter().flat_map(|u| &u.passages).collect();
        assert!(chunks.iter().all(|c| (c.file, c.version) == (None, Some(NOTE.id))));
        assert_eq!(chunks.iter().map(|c| c.seq).collect::<Vec<_>>(), [0, 1]);
        let asked = w.embedder.asked();
        assert_eq!(asked[0], [format!("{}{}", w.limits.embed_document_prefix, chunks[0].body)]);
        assert_eq!(rows.vectors[0].1, "[1,0]");
        assert!(w.parser.read().is_empty());
    }

    #[tokio::test]
    async fn a_files_units_and_passages_are_saved_and_numbered_through() {
        let mut w = parsing_to(vec![unit(1, "alpha beta gamma delta", false), unit(2, "epsilon", true)], vec![]);
        (w.limits.chunk_target_tokens, w.limits.chunk_max_tokens) = (2, 2);
        let log = run(&w, FILE).await;
        assert_eq!(log.first().map(String::as_str), Some("start"));
        assert_eq!(log.last().map(String::as_str), Some("publish"));
        assert_eq!(w.parser.read(), [Read { media_type: "application/pdf".into(), file: b"file".to_vec() }]);
        let rows = w.db.rows();
        let document = rows.document.as_ref().unwrap();
        assert_eq!(document.pages, Some((2, Some("application/x-pdf".into()))));
        let segments: Vec<_> = document.units.iter().filter_map(|u| u.segment.as_ref()).collect();
        let told: Vec<_> = segments.iter().map(|s| (s.number, s.method, s.producer.as_str())).collect();
        assert_eq!(told, [(1, "text", "p"), (2, "flagged", "p")]);
        assert_eq!(segments[0].body, "alpha beta gamma delta");
        let chunks: Vec<_> = document.units.iter().flat_map(|u| &u.passages).collect();
        assert!(chunks.len() > 2 && chunks.iter().all(|c| (c.file, c.version) == (Some(FILE.id), None)));
        assert_eq!(chunks.iter().map(|c| c.seq).collect::<Vec<_>>(), (0..document.passages).collect::<Vec<_>>());
        assert_eq!(chunks.last().unwrap().location, Location::Page { page: 2 });
    }

    #[tokio::test]
    async fn drawn_pictures_are_queued_for_removal_stored_and_recorded() {
        let mut w =
            parsing_to(vec![unit(1, "", false), unit(2, "", false)], vec![picture(2, "cGljdHVyZQ=="), picture(1, "")]);
        w.limits.picture_store_seconds = 9;
        w.gateway.describe(Err(Error::conflict("none chosen")));
        let log = run(&w, FILE).await;
        assert_eq!(&log[..3], ["start", "queue 1 pictures for 9", "save"]);
        let rows = w.db.rows();
        let document = rows.document.as_ref().unwrap();
        let told: Vec<_> =
            document.pictures.iter().map(|p| (p.unit, p.state, p.size, p.media_type.as_deref())).collect();
        assert_eq!(told, [(2, "pending", Some(7), Some("image/png")), (1, "unread", None, None)]);
        assert_eq!(document.pictures[0].location, Location::Page { page: 2 });
        assert_eq!(document.stored, [document.pictures[0].id]);
        assert_eq!(w.blobs.file(&document.stored[0].to_string()).unwrap(), "picture");
    }

    #[tokio::test]
    async fn a_parse_that_was_saved_is_not_made_again() {
        let w = worker();
        w.db.rows().parsed = true;
        assert_eq!(run(&w, FILE).await, ["start", "publish"]);
        assert!(w.parser.read().is_empty());
    }

    #[tokio::test]
    async fn a_file_with_neither_text_nor_pictures_fails_in_words() {
        let w = parsing_to(vec![unit(1, " \n", false)], vec![]);
        assert_eq!(run(&w, FILE).await, ["start", "fail No text was found in this file."]);
    }

    #[tokio::test]
    async fn nothing_is_saved_when_pictures_took_too_long_to_store_or_are_of_no_unit() {
        let slow = parsing_to(vec![unit(1, "text", false)], vec![picture(1, "cGljdHVyZQ==")]);
        slow.db.rows().kept = Some(0);
        let unreadable = parsing_to(vec![unit(1, "text", false)], vec![picture(1, "!")]);
        let beyond = parsing_to(vec![unit(1, "text", false)], vec![picture(2, "")]);
        let before = parsing_to(vec![unit(1, "text", false)], vec![picture(0, "")]);
        for w in [slow, unreadable, beyond, before] {
            let log = run(&w, FILE).await;
            assert_eq!(log.last().map(String::as_str), Some("release failed"), "{log:?}");
            assert!(w.db.rows().document.is_none());
        }
    }

    /// Each way a job can stop, and what the database is then told.
    fn stops() -> Vec<(Error, Option<String>)> {
        let deadline = worker().limits.quiz_deadline_seconds;
        let gateway = |code, message: &str| Error::new(code, message);
        let mut limited = gateway(Code::RateLimited, "limit");
        limited.retry_at = Some("noon".into());
        vec![
            (Error::lease_lost(), None),
            (Error::invalid("bad file"), Some("fail bad file".to_owned())),
            (gateway(Code::Unavailable, TIMED_OUT), Some("release failed".into())),
            (gateway(Code::Unavailable, yn_core::llm::GAVE_WAY), Some("release yield".into())),
            (gateway(Code::Unavailable, "down"), Some("release waiting".into())),
            (gateway(Code::RateLimited, "limit"), Some("release waiting".into())),
            (limited, Some(format!("release until noon {deadline}"))),
            (Error::internal("broke"), Some("release failed".into())),
            (Error::conflict("taken"), Some("release failed".into())),
        ]
    }

    #[tokio::test]
    async fn how_a_job_stopped_decides_what_becomes_of_it() {
        for (error, told) in stops() {
            let w = worker();
            w.db.fail_next("start", error);
            let want: Vec<String> = ["start".to_owned()].into_iter().chain(told).collect();
            assert_eq!(run(&w, NOTE).await, want);
        }
    }

    #[tokio::test]
    async fn a_job_is_dropped_without_a_word_once_its_lease_is_lost() {
        let mut w = worker();
        w.limits.job_renew_seconds = 0;
        w.db.rows().hang = Some("start");
        w.db.fail_next("renew", Error::unavailable(Dependency::Database));
        w.db.fail_next("renew", Error::lease_lost());
        assert_eq!(run(&w, NOTE).await, ["start", "renew", "renew"]);
    }

    #[tokio::test]
    async fn a_job_is_released_when_the_worker_is_told_to_stop() {
        let w = worker();
        w.db.rows().hang = Some("start");
        w.db.rows().claims.push_back(NOTE);
        let (tell, stop) = Shutdown::manual();
        let (ran, ()) = tokio::join!(w.run_one(&stop), async {
            tokio::task::yield_now().await;
            tell.send(true).unwrap();
        });
        assert!(ran.unwrap());
        assert_eq!(w.db.log(), ["claim any", "start", "release shutdown"]);
    }

    #[tokio::test]
    async fn a_jobs_model_is_reached_with_its_lease_and_for_so_long() {
        let w = worker();
        w.model("l");
        let timeout = job_call_timeout(&w.limits);
        assert_eq!(w.gateway.askers(), [Asker::Job { lease: "l".into(), timeout }]);
    }
}

#[cfg(test)]
mod service {
    use super::*;
    use crate::fake::{Claim, FakeWorker, worker};

    const UPLOAD: Claim = Claim { id: Uuid::from_u128(1), note: true, quiz: false };
    const QUIZ: Claim = Claim { id: Uuid::from_u128(2), note: false, quiz: true };

    /// Runs a worker on a thread of its own, so that one that never gives way still fails the test.
    /// It is told to stop after `for_millis`, if it has not left by then. Says whether it was told.
    fn served(worker: FakeWorker, drain: bool, for_millis: u64) -> bool {
        let (done, left) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let told = runtime.block_on(async {
                let (tell, stop) = Shutdown::manual();
                let serving = worker.run_forever(drain, stop);
                tokio::pin!(serving);
                tokio::select! {
                    () = &mut serving => return false,
                    () = tokio::time::sleep(Duration::from_millis(for_millis)) => {}
                }
                tell.send(true).unwrap();
                serving.await;
                true
            });
            done.send(told).unwrap();
        });
        left.recv_timeout(Duration::from_secs(10)).expect("the worker did not leave")
    }

    fn claims(log: &[String]) -> usize {
        log.iter().filter(|line| line.starts_with("claim")).count()
    }

    #[test]
    fn a_draining_worker_runs_every_job_of_both_kinds_and_leaves() {
        let w = worker();
        w.db.rows().claims.extend([QUIZ, UPLOAD]);
        let db = w.db.clone();
        let queue = w.queue.clone();
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        runtime.block_on(queue.send("job")).unwrap();
        assert!(!served(w, true, 5000));
        assert!(db.rows().claims.is_empty());
        assert!(db.log().contains(&"publish".to_owned()));
        assert_eq!(queue.deleted(), ["job"]);
    }

    #[test]
    fn a_worker_with_nothing_to_do_looks_again_only_after_a_while() {
        let w = worker();
        let db = w.db.clone();
        assert!(served(w, false, 300));
        let mut log = db.log();
        log.sort();
        assert_eq!(log, ["claim quiz", "claim upload"]);
    }

    #[test]
    fn after_a_message_the_worker_looks_for_the_next_at_once() {
        let w = worker();
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        runtime.block_on(w.queue.send("job")).unwrap();
        let db = w.db.clone();
        assert!(served(w, false, 300));
        assert_eq!(claims(&db.log()), 3);
    }

    #[test]
    fn a_queue_or_a_claim_that_fails_stops_nothing_else() {
        let w = worker();
        w.queue.fail("receive");
        w.db.fail_next("claim", Error::unavailable(Dependency::Database));
        let db = w.db.clone();
        assert!(!served(w, true, 5000));
        // Each loop looks once, and each is looked at once more on the way out.
        assert_eq!(claims(&db.log()), 4);
    }
}
