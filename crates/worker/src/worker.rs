//! Turns uploaded files and saved notes into searchable text. It reaches only the file or note
//! version named by the job it holds.

use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use bytes::Bytes;
use sqlx::PgPool;
use std::time::Duration;
use uuid::Uuid;
use yn_core::config::Limits;
use yn_core::db;
use yn_core::error::{Code, Error, Result};
use yn_core::llm::{Embedder, Embeddings, GAVE_WAY, TIMED_OUT, vector_text};
use yn_core::location::{Location, Unit};
use yn_core::log::{job as log_job, job_error as log_error};
use yn_core::model_client::GatewayModel;
use yn_core::parsing;
use yn_core::storage::{BlobStore, Blobs, JobQueue, Queue};
use yn_core::web::Shutdown;

pub struct Worker {
    pub db: PgPool,
    pub blobs: Blobs,
    pub queue: Queue,
    pub embedder: Embedder,
    pub parser_url: String,
    pub gateway_url: String,
    pub http: reqwest::Client,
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

/// The account and notebook it belongs to.
struct Owner {
    account: Uuid,
    notebook: Uuid,
    subject: Subject,
}

const FIND_JOB: &str = "SELECT coalesce(source_id, note_version_id, quiz_id), note_version_id IS NOT NULL,
    quiz_id IS NOT NULL, request_id FROM job WHERE id = $1";
const INSERT_SEGMENT: &str =
    "INSERT INTO segment (account_id, notebook_id, source_id, unit, location, method, producer, body)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8)";
const INSERT_CHUNK: &str =
    "INSERT INTO chunk (account_id, notebook_id, source_id, note_version_id, seq, location, body)
    VALUES ($1, $2, $3, $4, $5, $6, $7)";
/// The lease only reaches its own file's or version's passages.
const NEXT_BATCH: &str = "SELECT id, body FROM chunk
    WHERE coalesce(source_id, note_version_id) = $1 AND embedding IS NULL ORDER BY seq LIMIT $2";
const COUNT_EMBEDDED: &str = "UPDATE job SET chunks_embedded = (SELECT count(*) FROM chunk
    WHERE coalesce(source_id, note_version_id) = $1 AND embedding IS NOT NULL)
    WHERE coalesce(source_id, note_version_id) = $1";

impl Worker {
    /// Claims and runs one job. False when there is nothing to do.
    pub async fn run_one(&self, stop: &Shutdown) -> Result<bool> {
        self.run_next(None, stop).await
    }

    /// As `run_one`, taking only quizzes or only files and notes when `quizzes` says which.
    async fn run_next(&self, quizzes: Option<bool>, stop: &Shutdown) -> Result<bool> {
        let claim = sqlx::query_as("SELECT lease, job_id FROM claim_job($1)").bind(quizzes);
        let claimed: Option<(String, Uuid)> = claim.fetch_optional(&self.db).await?;
        let Some((lease, job)) = claimed else {
            return Ok(false);
        };
        let mut tx = db::as_lease(&self.db, &lease).await?;
        let found: (Uuid, bool, bool, String) = sqlx::query_as(FIND_JOB).bind(job).fetch_one(&mut *tx).await?;
        drop(tx);
        let (subject, request_id) = (Subject { id: found.0, note: found.1, quiz: found.2 }, found.3);
        yn_core::log::REQUEST_ID.scope(request_id, self.run(&lease, job, subject, stop)).await;
        Ok(true)
    }

    /// The model the leased job was queued with, through the gateway, within its owner's limits.
    pub fn model(&self, lease: &str) -> GatewayModel {
        GatewayModel::for_job(self.http.clone(), &self.gateway_url, lease, job_call_timeout(&self.limits))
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
                self.call(lease, "SELECT release_job('shutdown')").await.ok();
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
            let renewed = self.call(lease, "SELECT renew_lease()").await;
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
            Code::Invalid => self.fail(lease, &outcome.message).await,
            // A call that was sent and ran out of time may have been paid for, so it is counted:
            // material a model cannot get through in time is not tried for ever.
            Code::Unavailable if outcome.message == TIMED_OUT => self.call(lease, "SELECT release_job('failed')").await,
            // Back soon, and no longer a wait each time.
            Code::Unavailable if outcome.message == GAVE_WAY => self.call(lease, "SELECT release_job('yield')").await,
            // An offline dependency never fails the job, nor does its owner's limit running out, which
            // is not asked about again before the time it gave.
            Code::RateLimited if outcome.retry_at.is_some() => self.wait_until(lease, outcome).await,
            Code::Unavailable | Code::RateLimited => self.call(lease, "SELECT release_job('waiting')").await,
            _ => self.call(lease, "SELECT release_job('failed')").await,
        };
        settled.err().map_or(outcome.code, |e| e.code)
    }

    async fn wait_until(&self, lease: &str, limit: &Error) -> Result<()> {
        let mut tx = db::as_lease(&self.db, lease).await?;
        let release = sqlx::query("SELECT release_until($1::timestamptz, $2)").bind(&limit.retry_at);
        release.bind(self.limits.quiz_deadline_seconds as i64).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn call(&self, lease: &str, sql: &'static str) -> Result<()> {
        let mut tx = db::as_lease(&self.db, lease).await?;
        sqlx::query(sql).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn fail(&self, lease: &str, reason: &str) -> Result<()> {
        let mut tx = db::as_lease(&self.db, lease).await?;
        sqlx::query("SELECT ingest_fail($1)").bind(reason).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn ingest(&self, lease: &str, subject: Subject) -> Result<()> {
        self.call(lease, "SELECT ingest_start()").await?;
        let mut tx = db::as_lease(&self.db, lease).await?;
        let find = "SELECT parsed FROM job WHERE coalesce(source_id, note_version_id) = $1";
        let (parsed,): (bool,) = sqlx::query_as(find).bind(subject.id).fetch_one(&mut *tx).await?;
        drop(tx);
        // Parsing is redone only if its result was not saved.
        if !parsed {
            let units = self.read(lease, subject).await?;
            let pictures = self.store_pictures(lease, &units).await?;
            self.save(lease, subject, &units, &pictures).await?;
        }
        self.embed_remaining(lease, subject.id).await?;
        if !subject.note && !self.read_pictures(lease, subject.id).await? {
            // A share of a file's pictures is read in each turn, so other jobs are not kept waiting.
            return self.call(lease, "SELECT release_job('turn')").await;
        }
        self.call(lease, "SELECT ingest_publish()").await
    }

    async fn read(&self, lease: &str, subject: Subject) -> Result<parsing::Parsed> {
        if subject.note {
            return self.read_note(lease, subject.id).await;
        }
        self.read_file(lease, subject.id).await
    }

    async fn read_note(&self, lease: &str, version: Uuid) -> Result<parsing::Parsed> {
        let mut tx = db::as_lease(&self.db, lease).await?;
        let find = "SELECT body FROM note_version WHERE id = $1";
        let (body,): (String,) = sqlx::query_as(find).bind(version).fetch_one(&mut *tx).await?;
        let units = yn_core::units::markdown(&body, self.limits.max_heading_chars);
        Ok(parsing::Parsed { producer: "note".into(), units, media_type: None, pictures: vec![] })
    }

    async fn read_file(&self, lease: &str, source: Uuid) -> Result<parsing::Parsed> {
        let mut tx = db::as_lease(&self.db, lease).await?;
        let find = "SELECT media_type FROM source WHERE id = $1";
        let (media_type,): (String,) = sqlx::query_as(find).bind(source).fetch_one(&mut *tx).await?;
        drop(tx);
        let stored = self.blobs.get(&source.to_string()).await?;
        let file = stored.bytes().await.map_err(|_| Error::unavailable(yn_core::error::Dependency::FileStore))?;
        let timeout = parse_timeout(&self.limits);
        let parsed = parsing::parse(&self.http, &self.parser_url, &media_type, file.to_vec(), timeout).await?;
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
        let mut tx = db::as_lease(&self.db, lease).await?;
        let queue = sqlx::query("SELECT queue_pictures($1, $2)").bind(&ids).bind(self.limits.picture_store_seconds);
        queue.execute(&mut *tx).await?;
        tx.commit().await?;
        for one in &stored {
            if let Some(bytes) = &one.bytes {
                self.blobs.put(&one.id.to_string(), bytes.clone()).await?;
            }
        }
        Ok(stored)
    }

    async fn save(&self, lease: &str, subject: Subject, parsed: &parsing::Parsed, pictures: &[Stored]) -> Result<()> {
        let mut tx = db::as_lease(&self.db, lease).await?;
        sqlx::query("SELECT hold_lease()").execute(&mut *tx).await?;
        let owner = find_owner(&mut tx, subject).await?;
        clear(&mut tx, subject.id).await?;
        let chunks = self.save_units(&mut tx, &owner, parsed).await?;
        insert_pictures(&mut tx, &owner, parsed, pictures).await?;
        keep_stored(&mut tx, pictures).await?;
        if !subject.note {
            let count = "UPDATE source SET pages = $2, media_type = coalesce($3, media_type) WHERE id = $1";
            let query = sqlx::query(count).bind(subject.id).bind(parsed.units.len() as i32);
            query.bind(&parsed.media_type).execute(&mut *tx).await?;
        }
        let done = "UPDATE job SET parsed = true, chunks_total = $2, chunks_embedded = 0
            WHERE coalesce(source_id, note_version_id) = $1";
        sqlx::query(done).bind(subject.id).bind(chunks).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Saves a file's units, and the passages of each. Returns how many passages there are.
    async fn save_units(&self, tx: &mut db::Tx, owner: &Owner, parsed: &parsing::Parsed) -> Result<i32> {
        let mut seq = 0i32;
        for (number, unit) in (1..).zip(&parsed.units) {
            if !owner.subject.note {
                insert_segment(tx, owner, number, unit, &parsed.producer).await?;
            }
            seq = self.save_passages(tx, owner, seq, unit).await?;
        }
        Ok(seq)
    }

    async fn save_passages(&self, tx: &mut db::Tx, owner: &Owner, mut seq: i32, unit: &Unit) -> Result<i32> {
        let (target, max) = (self.limits.chunk_target_tokens, self.limits.chunk_max_tokens);
        for body in yn_core::chunking::chunk(&unit.text, target, max) {
            // A passage is an exact slice of its unit.
            let start = body.as_ptr() as usize - unit.text.as_ptr() as usize;
            let location = unit.location.narrowed(&unit.text, start, body.len());
            insert_chunk(tx, owner, seq, &location, body).await?;
            seq += 1;
        }
        Ok(seq)
    }

    /// Only the chunks that have no vector, so a restart resumes where it stopped.
    pub(super) async fn embed_remaining(&self, lease: &str, source: Uuid) -> Result<()> {
        loop {
            let batch = self.next_batch(lease, source).await?;
            if batch.is_empty() {
                return Ok(());
            }
            let prefix = &self.limits.embed_document_prefix;
            let inputs: Vec<String> = batch.iter().map(|(_, body)| format!("{prefix}{body}")).collect();
            let timeout = Duration::from_secs(self.limits.embed_batch_seconds);
            let vectors = self.embedder.embed(&inputs, timeout).await?;
            self.save_vectors(lease, source, &batch, &vectors).await?;
        }
    }

    async fn next_batch(&self, lease: &str, source: Uuid) -> Result<Vec<(Uuid, String)>> {
        let mut tx = db::as_lease(&self.db, lease).await?;
        let batch = sqlx::query_as(NEXT_BATCH).bind(source).bind(self.limits.embed_batch).fetch_all(&mut *tx).await?;
        Ok(batch)
    }

    async fn save_vectors(
        &self,
        lease: &str,
        source: Uuid,
        batch: &[(Uuid, String)],
        vectors: &[Vec<f32>],
    ) -> Result<()> {
        let mut tx = db::as_lease(&self.db, lease).await?;
        sqlx::query("SELECT hold_lease()").execute(&mut *tx).await?;
        for ((id, _), vector) in batch.iter().zip(vectors) {
            let set = "UPDATE chunk SET embedding = $2::vector, embedding_model = $3 WHERE id = $1";
            sqlx::query(set).bind(id).bind(vector_text(vector)).bind(&self.embedder.model).execute(&mut *tx).await?;
        }
        sqlx::query(COUNT_EMBEDDED).bind(source).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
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

/// Takes the pictures now recorded off the removal queue. One already taken for removal was stored
/// too slowly: the attempt fails, and another stores them again.
async fn keep_stored(tx: &mut db::Tx, pictures: &[Stored]) -> Result<()> {
    let ids = uploaded(pictures);
    let unqueue = "DELETE FROM file_cleanup WHERE source_id = ANY($1)";
    let kept = sqlx::query(unqueue).bind(&ids).execute(&mut **tx).await?.rows_affected();
    if kept == ids.len() as u64 { Ok(()) } else { Err(Error::internal("storing pictures took too long")) }
}

const INSERT_PICTURE: &str = "INSERT INTO picture
    (id, account_id, notebook_id, source_id, unit, location, media_type, size_bytes, state)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)";

/// `pictures` are those of `parsed`, in its order. One that was never drawn is recorded as unread.
async fn insert_pictures(tx: &mut db::Tx, o: &Owner, parsed: &parsing::Parsed, pictures: &[Stored]) -> Result<()> {
    for (stored, picture) in pictures.iter().zip(&parsed.pictures) {
        let at = (stored.unit as usize).checked_sub(1).and_then(|n| parsed.units.get(n));
        let unit = at.ok_or_else(|| Error::internal("a picture of no unit"))?;
        let size = stored.bytes.as_ref().map(|b| b.len() as i64);
        let media_type = size.map(|_| &picture.media_type);
        let state = if size.is_some() { "pending" } else { "unread" };
        let query = sqlx::query(INSERT_PICTURE).bind(stored.id).bind(o.account).bind(o.notebook).bind(o.subject.id);
        let query = query.bind(stored.unit as i32).bind(sqlx::types::Json(&unit.location));
        query.bind(media_type).bind(size).bind(state).execute(&mut **tx).await?;
    }
    Ok(())
}

/// What an earlier attempt saved.
async fn clear(tx: &mut db::Tx, subject: Uuid) -> Result<()> {
    for sql in [
        "DELETE FROM segment WHERE source_id = $1",
        "DELETE FROM picture WHERE source_id = $1",
        "DELETE FROM chunk WHERE coalesce(source_id, note_version_id) = $1",
    ] {
        sqlx::query(sql).bind(subject).execute(&mut **tx).await?;
    }
    Ok(())
}

async fn find_owner(tx: &mut db::Tx, subject: Subject) -> Result<Owner> {
    let find = "SELECT account_id, notebook_id FROM job WHERE coalesce(source_id, note_version_id) = $1";
    let (account, notebook): (Uuid, Uuid) = sqlx::query_as(find).bind(subject.id).fetch_one(&mut **tx).await?;
    Ok(Owner { account, notebook, subject })
}

async fn insert_segment(tx: &mut db::Tx, o: &Owner, number: i32, unit: &Unit, producer: &str) -> Result<()> {
    let method = if unit.flagged { "flagged" } else { "text" };
    let query = sqlx::query(INSERT_SEGMENT).bind(o.account).bind(o.notebook).bind(o.subject.id).bind(number);
    let query = query.bind(sqlx::types::Json(&unit.location)).bind(method).bind(producer);
    query.bind(&unit.text).execute(&mut **tx).await?;
    Ok(())
}

async fn insert_chunk(tx: &mut db::Tx, o: &Owner, seq: i32, location: &Location, body: &str) -> Result<()> {
    let (file, version) = if o.subject.note { (None, Some(o.subject.id)) } else { (Some(o.subject.id), None) };
    let query = sqlx::query(INSERT_CHUNK).bind(o.account).bind(o.notebook).bind(file).bind(version);
    query.bind(seq).bind(sqlx::types::Json(location)).bind(body).execute(&mut **tx).await?;
    Ok(())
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
