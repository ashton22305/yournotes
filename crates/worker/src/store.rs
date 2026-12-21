//! The queries of the worker and of maintenance, behind traits so that their decisions can be
//! tested without a database. Each method is one statement or one transaction.

use sqlx::PgPool;
use std::future::Future;
use uuid::Uuid;
use yn_answers::quiz::State;
use yn_core::db;
use yn_core::error::Result;
use yn_core::location::Location;

/// What a job reads or makes, and the request that asked for it.
pub struct JobRow {
    pub id: Uuid,
    pub note: bool,
    pub quiz: bool,
    pub request_id: String,
}

/// Everything that parsing a file or note yields, saved together.
#[derive(Clone)]
pub struct Document {
    pub subject: Uuid,
    pub units: Vec<UnitRows>,
    pub pictures: Vec<PictureRow>,
    /// Stored pictures, to be taken off the removal queue.
    pub stored: Vec<Uuid>,
    /// A file's page count and what its content turned out to be. None for a note.
    pub pages: Option<(i32, Option<String>)>,
    pub passages: i32,
}

#[derive(Clone)]
pub struct UnitRows {
    /// Only a file's units are kept as segments.
    pub segment: Option<SegmentRow>,
    pub passages: Vec<ChunkRow>,
}

#[derive(Clone)]
pub struct SegmentRow {
    pub number: i32,
    pub location: Location,
    pub method: &'static str,
    pub producer: String,
    pub body: String,
}

/// A passage of a file or of a note version.
#[derive(Clone)]
pub struct ChunkRow {
    pub file: Option<Uuid>,
    pub version: Option<Uuid>,
    pub seq: i32,
    pub location: Location,
    pub body: String,
}

#[derive(Clone)]
pub struct PictureRow {
    pub id: Uuid,
    pub unit: i32,
    pub location: Location,
    pub media_type: Option<String>,
    pub size: Option<i64>,
    pub state: &'static str,
}

/// A picture still to be read.
#[derive(Clone, sqlx::FromRow)]
pub struct Pending {
    pub id: Uuid,
    pub media_type: String,
}

/// The state a file's picture is to be given.
pub struct Mark<'a> {
    pub source: Uuid,
    pub picture: Uuid,
    pub state: &'a str,
}

/// A passage of a quiz's material: its file or note, whether it is a note, its title, where it is
/// and what it says.
pub type PassageRow = (Uuid, bool, String, sqlx::types::Json<Location>, String);

/// A leased quiz as it was left.
pub struct QuizRow {
    pub requested: i32,
    pub age_seconds: i64,
    pub state: Option<State>,
    pub asked: Vec<String>,
    pub passages: Vec<PassageRow>,
}

/// The worker's database. Every method that takes a lease reaches only what that lease does.
pub trait Jobs: Sync {
    /// The lease and id of a job, taking only quizzes or only files and notes when `quizzes` says.
    fn claim(&self, quizzes: Option<bool>) -> impl Future<Output = Result<Option<(String, Uuid)>>> + Send;
    fn job(&self, lease: &str, job: Uuid) -> impl Future<Output = Result<JobRow>> + Send;
    fn renew(&self, lease: &str) -> impl Future<Output = Result<()>> + Send;
    fn release(&self, lease: &str, why: &str) -> impl Future<Output = Result<()>> + Send;
    fn release_until(&self, lease: &str, at: &str, quiz_seconds: i64) -> impl Future<Output = Result<()>> + Send;
    fn fail(&self, lease: &str, reason: &str) -> impl Future<Output = Result<()>> + Send;
    fn start(&self, lease: &str) -> impl Future<Output = Result<()>> + Send;
    fn publish_text(&self, lease: &str) -> impl Future<Output = Result<()>> + Send;
    fn publish(&self, lease: &str) -> impl Future<Output = Result<()>> + Send;

    /// Whether the parse was saved.
    fn parsed(&self, lease: &str, subject: Uuid) -> impl Future<Output = Result<bool>> + Send;
    fn note_body(&self, lease: &str, version: Uuid) -> impl Future<Output = Result<String>> + Send;
    fn media_type(&self, lease: &str, source: Uuid) -> impl Future<Output = Result<String>> + Send;
    fn queue_pictures(&self, lease: &str, ids: &[Uuid], seconds: i32) -> impl Future<Output = Result<()>> + Send;

    /// Replaces what an earlier attempt saved. `kept` is told how many of the stored pictures were
    /// still off limits to removal; if it refuses, nothing is saved.
    fn save<F>(&self, lease: &str, document: &Document, kept: F) -> impl Future<Output = Result<()>> + Send
    where
        F: FnOnce(u64) -> Result<()> + Send;

    /// Passages that have no vector yet, in order.
    fn unembedded(
        &self,
        lease: &str,
        subject: Uuid,
        limit: i64,
    ) -> impl Future<Output = Result<Vec<(Uuid, String)>>> + Send;
    /// `vectors` pairs a passage with its vector as text.
    fn save_vectors(
        &self,
        lease: &str,
        subject: Uuid,
        model: &str,
        vectors: &[(Uuid, String)],
    ) -> impl Future<Output = Result<()>> + Send;

    fn pending_pictures(&self, lease: &str, source: Uuid) -> impl Future<Output = Result<Vec<Pending>>> + Send;
    /// How many times the picture has now been refused.
    fn count_refusal(&self, lease: &str, picture: Uuid) -> impl Future<Output = Result<i32>> + Send;
    /// How many times the picture has now run out of time.
    fn count_timeout(&self, lease: &str, picture: Uuid) -> impl Future<Output = Result<i32>> + Send;
    /// How many of a file's pictures were read, and how many given up after `timeouts`.
    fn progress(&self, lease: &str, source: Uuid, timeouts: i32) -> impl Future<Output = Result<(i64, i64)>> + Send;
    /// Marks a picture. Given `split`, it first saves the passages that makes of the page's own
    /// text, each with its kind.
    fn keep_picture<F>(&self, lease: &str, mark: Mark<'_>, split: Option<F>) -> impl Future<Output = Result<()>> + Send
    where
        F: FnOnce(&str) -> Vec<(String, &'static str)> + Send;
    fn set_notice(&self, lease: &str, source: Uuid, notice: Option<&str>) -> impl Future<Output = Result<()>> + Send;
    fn leave_unread(&self, lease: &str, source: Uuid) -> impl Future<Output = Result<()>> + Send;
    /// A file's pictures, those unread, and whether it has any passage.
    fn pictured(&self, lease: &str, source: Uuid) -> impl Future<Output = Result<(i64, i64, bool)>> + Send;

    /// None when the lease holds no quiz.
    fn quiz(&self, lease: &str) -> impl Future<Output = Result<Option<QuizRow>>> + Send;
    fn save_quiz(
        &self,
        lease: &str,
        questions: Vec<serde_json::Value>,
        state: &State,
    ) -> impl Future<Output = Result<()>> + Send;
    fn publish_quiz(&self, lease: &str, none: &str) -> impl Future<Output = Result<()>> + Send;
}

/// Maintenance's database.
pub trait Housekeeping: Sync {
    fn sweep(&self) -> impl Future<Output = Result<()>> + Send;
    /// Stored files whose records are gone, the longest waiting first.
    fn files_to_remove(&self) -> impl Future<Output = Result<Vec<Uuid>>> + Send;
    fn forget_file(&self, id: Uuid) -> impl Future<Output = Result<()>> + Send;
    /// Jobs whose queue message was lost.
    fn waiting_jobs(&self) -> impl Future<Output = Result<Vec<Uuid>>> + Send;
}

const FIND_JOB: &str = "SELECT coalesce(source_id, note_version_id, quiz_id), note_version_id IS NOT NULL,
    quiz_id IS NOT NULL, request_id FROM job WHERE id = $1";
const INSERT_SEGMENT: &str =
    "INSERT INTO segment (account_id, notebook_id, source_id, unit, location, method, producer, body)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8)";
const INSERT_CHUNK: &str =
    "INSERT INTO chunk (account_id, notebook_id, source_id, note_version_id, seq, location, body)
    VALUES ($1, $2, $3, $4, $5, $6, $7)";
const INSERT_PICTURE: &str = "INSERT INTO picture
    (id, account_id, notebook_id, source_id, unit, location, media_type, size_bytes, state)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)";
/// The lease only reaches its own file's or version's passages.
const NEXT_BATCH: &str = "SELECT id, body FROM chunk
    WHERE coalesce(source_id, note_version_id) = $1 AND embedding IS NULL ORDER BY seq LIMIT $2";
const COUNT_EMBEDDED: &str = "UPDATE job SET chunks_embedded = (SELECT count(*) FROM chunk
    WHERE coalesce(source_id, note_version_id) = $1 AND embedding IS NOT NULL)
    WHERE coalesce(source_id, note_version_id) = $1";
const PENDING: &str = "SELECT id, media_type FROM picture WHERE source_id = $1 AND state = 'pending' ORDER BY unit";
const HELD: &str = "SELECT count(*), count(*) FILTER (WHERE state = 'unread'),
    EXISTS (SELECT 1 FROM chunk WHERE source_id = $1) FROM picture WHERE source_id = $1";
const UNREAD_ALL: &str = "UPDATE picture SET state = 'unread' WHERE source_id = $1 AND state = 'pending'";
const TIMED_OUT_ONCE: &str = "UPDATE picture SET timeouts = timeouts + 1 WHERE id = $1 RETURNING timeouts";
const REFUSED_ONCE: &str = "UPDATE picture SET refusals = refusals + 1 WHERE id = $1 RETURNING refusals";
const PROGRESS: &str = "SELECT count(*) FILTER (WHERE state = 'read'),
    count(*) FILTER (WHERE state = 'unread' AND timeouts >= $2) FROM picture WHERE source_id = $1";
// What the job waited for before it got somewhere says nothing about the next wait.
const RESET_WAITS: &str = "UPDATE job SET waits = 0 WHERE source_id = $1";
const SET_NOTICE: &str = "UPDATE source SET notice = $2 WHERE id = $1";
const PAGE_TEXT: &str = "SELECT s.body FROM segment s JOIN picture p ON p.source_id = s.source_id AND p.unit = s.unit
    WHERE p.id = $1";
const INSERT_PICTURE_PASSAGE: &str = "INSERT INTO chunk
    (account_id, notebook_id, source_id, seq, location, body, kind)
    SELECT p.account_id, p.notebook_id, p.source_id,
           coalesce((SELECT max(seq) + 1 FROM chunk WHERE source_id = p.source_id), 0), p.location, $2, $3
    FROM picture p WHERE p.id = $1";
const COUNT_PASSAGES: &str = "UPDATE job SET chunks_total = (SELECT count(*) FROM chunk WHERE source_id = $1)
    WHERE source_id = $1";

/// A transaction under the lease that the job still holds, locked until it ends.
async fn held(pool: &PgPool, lease: &str) -> Result<db::Tx> {
    let mut tx = db::as_lease(pool, lease).await?;
    sqlx::query("SELECT hold_lease()").execute(&mut *tx).await?;
    Ok(tx)
}

/// One statement, in a transaction of its own under the lease.
async fn run(pool: &PgPool, lease: &str, sql: &'static str) -> Result<()> {
    let mut tx = db::as_lease(pool, lease).await?;
    sqlx::query(sql).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

/// The account and notebook a job belongs to.
type Owner = (Uuid, Uuid);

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

async fn insert_unit(tx: &mut db::Tx, (account, notebook): Owner, subject: Uuid, unit: &UnitRows) -> Result<()> {
    if let Some(s) = &unit.segment {
        let query = sqlx::query(INSERT_SEGMENT).bind(account).bind(notebook).bind(subject).bind(s.number);
        let query = query.bind(sqlx::types::Json(&s.location)).bind(s.method).bind(&s.producer);
        query.bind(&s.body).execute(&mut **tx).await?;
    }
    for c in &unit.passages {
        let query = sqlx::query(INSERT_CHUNK).bind(account).bind(notebook).bind(c.file).bind(c.version);
        query.bind(c.seq).bind(sqlx::types::Json(&c.location)).bind(&c.body).execute(&mut **tx).await?;
    }
    Ok(())
}

async fn insert_picture(tx: &mut db::Tx, (account, notebook): Owner, subject: Uuid, p: &PictureRow) -> Result<()> {
    let query = sqlx::query(INSERT_PICTURE).bind(p.id).bind(account).bind(notebook).bind(subject);
    let query = query.bind(p.unit).bind(sqlx::types::Json(&p.location));
    query.bind(&p.media_type).bind(p.size).bind(p.state).execute(&mut **tx).await?;
    Ok(())
}

/// What the file and its job are told of what was saved.
async fn count(tx: &mut db::Tx, document: &Document) -> Result<()> {
    let subject = document.subject;
    if let Some((pages, media_type)) = &document.pages {
        let count = "UPDATE source SET pages = $2, media_type = coalesce($3, media_type) WHERE id = $1";
        sqlx::query(count).bind(subject).bind(pages).bind(media_type).execute(&mut **tx).await?;
    }
    let done = "UPDATE job SET parsed = true, chunks_total = $2, chunks_embedded = 0
        WHERE coalesce(source_id, note_version_id) = $1";
    sqlx::query(done).bind(subject).bind(document.passages).execute(&mut **tx).await?;
    Ok(())
}

impl Jobs for PgPool {
    async fn claim(&self, quizzes: Option<bool>) -> Result<Option<(String, Uuid)>> {
        let claim = sqlx::query_as("SELECT lease, job_id FROM claim_job($1)").bind(quizzes);
        Ok(claim.fetch_optional(self).await?)
    }

    async fn job(&self, lease: &str, job: Uuid) -> Result<JobRow> {
        let mut tx = db::as_lease(self, lease).await?;
        let (id, note, quiz, request_id) = sqlx::query_as(FIND_JOB).bind(job).fetch_one(&mut *tx).await?;
        Ok(JobRow { id, note, quiz, request_id })
    }

    async fn renew(&self, lease: &str) -> Result<()> {
        run(self, lease, "SELECT renew_lease()").await
    }

    async fn release(&self, lease: &str, why: &str) -> Result<()> {
        let mut tx = db::as_lease(self, lease).await?;
        sqlx::query("SELECT release_job($1)").bind(why).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn release_until(&self, lease: &str, at: &str, quiz_seconds: i64) -> Result<()> {
        let mut tx = db::as_lease(self, lease).await?;
        let release = sqlx::query("SELECT release_until($1::timestamptz, $2)").bind(at);
        release.bind(quiz_seconds).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn fail(&self, lease: &str, reason: &str) -> Result<()> {
        let mut tx = db::as_lease(self, lease).await?;
        sqlx::query("SELECT ingest_fail($1)").bind(reason).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn start(&self, lease: &str) -> Result<()> {
        run(self, lease, "SELECT ingest_start()").await
    }

    async fn publish_text(&self, lease: &str) -> Result<()> {
        run(self, lease, "SELECT ingest_publish_text()").await
    }

    async fn publish(&self, lease: &str) -> Result<()> {
        run(self, lease, "SELECT ingest_publish()").await
    }

    async fn parsed(&self, lease: &str, subject: Uuid) -> Result<bool> {
        let mut tx = db::as_lease(self, lease).await?;
        let find = "SELECT parsed FROM job WHERE coalesce(source_id, note_version_id) = $1";
        let (parsed,) = sqlx::query_as(find).bind(subject).fetch_one(&mut *tx).await?;
        Ok(parsed)
    }

    async fn note_body(&self, lease: &str, version: Uuid) -> Result<String> {
        let mut tx = db::as_lease(self, lease).await?;
        let find = "SELECT body FROM note_version WHERE id = $1";
        let (body,) = sqlx::query_as(find).bind(version).fetch_one(&mut *tx).await?;
        Ok(body)
    }

    async fn media_type(&self, lease: &str, source: Uuid) -> Result<String> {
        let mut tx = db::as_lease(self, lease).await?;
        let find = "SELECT media_type FROM source WHERE id = $1";
        let (media_type,) = sqlx::query_as(find).bind(source).fetch_one(&mut *tx).await?;
        Ok(media_type)
    }

    async fn queue_pictures(&self, lease: &str, ids: &[Uuid], seconds: i32) -> Result<()> {
        let mut tx = db::as_lease(self, lease).await?;
        let queue = sqlx::query("SELECT queue_pictures($1, $2)").bind(ids).bind(seconds);
        queue.execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn save<F>(&self, lease: &str, document: &Document, kept: F) -> Result<()>
    where
        F: FnOnce(u64) -> Result<()> + Send,
    {
        let subject = document.subject;
        let mut tx = held(self, lease).await?;
        let find = "SELECT account_id, notebook_id FROM job WHERE coalesce(source_id, note_version_id) = $1";
        let owner: Owner = sqlx::query_as(find).bind(subject).fetch_one(&mut *tx).await?;
        clear(&mut tx, subject).await?;
        for unit in &document.units {
            insert_unit(&mut tx, owner, subject, unit).await?;
        }
        for picture in &document.pictures {
            insert_picture(&mut tx, owner, subject, picture).await?;
        }
        let unqueue = "DELETE FROM file_cleanup WHERE source_id = ANY($1)";
        kept(sqlx::query(unqueue).bind(&document.stored).execute(&mut *tx).await?.rows_affected())?;
        count(&mut tx, document).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn unembedded(&self, lease: &str, subject: Uuid, limit: i64) -> Result<Vec<(Uuid, String)>> {
        let mut tx = db::as_lease(self, lease).await?;
        Ok(sqlx::query_as(NEXT_BATCH).bind(subject).bind(limit).fetch_all(&mut *tx).await?)
    }

    async fn save_vectors(&self, lease: &str, subject: Uuid, model: &str, vectors: &[(Uuid, String)]) -> Result<()> {
        let mut tx = held(self, lease).await?;
        for (id, vector) in vectors {
            let set = "UPDATE chunk SET embedding = $2::vector, embedding_model = $3 WHERE id = $1";
            sqlx::query(set).bind(id).bind(vector).bind(model).execute(&mut *tx).await?;
        }
        sqlx::query(COUNT_EMBEDDED).bind(subject).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn pending_pictures(&self, lease: &str, source: Uuid) -> Result<Vec<Pending>> {
        let mut tx = db::as_lease(self, lease).await?;
        Ok(sqlx::query_as(PENDING).bind(source).fetch_all(&mut *tx).await?)
    }

    async fn count_refusal(&self, lease: &str, picture: Uuid) -> Result<i32> {
        let mut tx = held(self, lease).await?;
        let (refusals,) = sqlx::query_as(REFUSED_ONCE).bind(picture).fetch_one(&mut *tx).await?;
        tx.commit().await?;
        Ok(refusals)
    }

    async fn count_timeout(&self, lease: &str, picture: Uuid) -> Result<i32> {
        let mut tx = held(self, lease).await?;
        let (timeouts,) = sqlx::query_as(TIMED_OUT_ONCE).bind(picture).fetch_one(&mut *tx).await?;
        tx.commit().await?;
        Ok(timeouts)
    }

    async fn progress(&self, lease: &str, source: Uuid, timeouts: i32) -> Result<(i64, i64)> {
        let mut tx = db::as_lease(self, lease).await?;
        let query = sqlx::query_as(PROGRESS).bind(source).bind(timeouts);
        Ok(query.fetch_one(&mut *tx).await?)
    }

    async fn keep_picture<F>(
        &self,
        lease: &str,
        Mark { source, picture, state }: Mark<'_>,
        split: Option<F>,
    ) -> Result<()>
    where
        F: FnOnce(&str) -> Vec<(String, &'static str)> + Send,
    {
        let mut tx = held(self, lease).await?;
        if let Some(split) = split {
            let (layer,): (String,) = sqlx::query_as(PAGE_TEXT).bind(picture).fetch_one(&mut *tx).await?;
            for (body, kind) in split(&layer) {
                sqlx::query(INSERT_PICTURE_PASSAGE).bind(picture).bind(body).bind(kind).execute(&mut *tx).await?;
            }
        }
        let mark = "UPDATE picture SET state = $2 WHERE id = $1";
        sqlx::query(mark).bind(picture).bind(state).execute(&mut *tx).await?;
        sqlx::query(COUNT_PASSAGES).bind(source).execute(&mut *tx).await?;
        sqlx::query(RESET_WAITS).bind(source).execute(&mut *tx).await?;
        // Whatever held the pictures up has passed.
        sqlx::query(SET_NOTICE).bind(source).bind(None::<String>).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn set_notice(&self, lease: &str, source: Uuid, notice: Option<&str>) -> Result<()> {
        let mut tx = held(self, lease).await?;
        sqlx::query(SET_NOTICE).bind(source).bind(notice).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn leave_unread(&self, lease: &str, source: Uuid) -> Result<()> {
        let mut tx = held(self, lease).await?;
        sqlx::query(UNREAD_ALL).bind(source).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn pictured(&self, lease: &str, source: Uuid) -> Result<(i64, i64, bool)> {
        let mut tx = db::as_lease(self, lease).await?;
        Ok(sqlx::query_as(HELD).bind(source).fetch_one(&mut *tx).await?)
    }

    async fn quiz(&self, lease: &str) -> Result<Option<QuizRow>> {
        let mut tx = db::as_lease(self, lease).await?;
        // Requested, age in seconds, how far it has got.
        let found: Option<(i32, i64, Option<sqlx::types::Json<State>>)> =
            sqlx::query_as("SELECT * FROM quiz_state()").fetch_optional(&mut *tx).await?;
        let Some((requested, age_seconds, state)) = found else {
            return Ok(None);
        };
        let asked: Vec<(String,)> = sqlx::query_as("SELECT quiz_asked()").fetch_all(&mut *tx).await?;
        let find = "SELECT doc, note, title, location, body FROM quiz_passages()";
        let passages = sqlx::query_as(find).fetch_all(&mut *tx).await?;
        let asked = asked.into_iter().map(|(text,)| text).collect();
        Ok(Some(QuizRow { requested, age_seconds, state: state.map(|s| s.0), asked, passages }))
    }

    async fn save_quiz(&self, lease: &str, questions: Vec<serde_json::Value>, state: &State) -> Result<()> {
        let mut tx = db::as_lease(self, lease).await?;
        let query = sqlx::query("SELECT quiz_save($1, $2)").bind(sqlx::types::Json(questions));
        query.bind(sqlx::types::Json(state)).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn publish_quiz(&self, lease: &str, none: &str) -> Result<()> {
        let mut tx = db::as_lease(self, lease).await?;
        sqlx::query("SELECT quiz_publish($1)").bind(none).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
}

impl Housekeeping for PgPool {
    async fn sweep(&self) -> Result<()> {
        sqlx::query("SELECT sweep()").execute(self).await?;
        Ok(())
    }

    async fn files_to_remove(&self) -> Result<Vec<Uuid>> {
        let gone: Vec<(Uuid,)> =
            sqlx::query_as("SELECT source_id FROM file_cleanup WHERE queued_at <= now() ORDER BY queued_at LIMIT 500")
                .fetch_all(self)
                .await?;
        Ok(gone.into_iter().map(|(id,)| id).collect())
    }

    async fn forget_file(&self, id: Uuid) -> Result<()> {
        sqlx::query("DELETE FROM file_cleanup WHERE source_id = $1").bind(id).execute(self).await?;
        Ok(())
    }

    async fn waiting_jobs(&self) -> Result<Vec<Uuid>> {
        let waiting: Vec<(Uuid,)> = sqlx::query_as("SELECT waiting_jobs()").fetch_all(self).await?;
        Ok(waiting.into_iter().map(|(job,)| job).collect())
    }
}
