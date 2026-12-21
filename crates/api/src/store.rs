//! What the api asks of the database. Each method is one statement, so that the decisions between
//! them stay with the callers and are tested with a fake; a transaction is one `Transaction`,
//! which is rolled back unless it is committed.

use crate::chat::{Citation, Conversation, MessageRow, NewCitation, NewMessage, Slot};
use crate::content::{Arrived, FileRow, Notebook, Retitle, TextUnit};
use crate::notes::{Note, VersionRow};
use crate::quizzes::{QuestionRow, Quiz, Sitting, Wanted};
use sqlx::PgPool;
use std::future::Future;
use uuid::Uuid;
use yn_core::db;
use yn_core::error::Result;

pub trait Store: Send + Sync {
    type Tx: Transaction;

    /// A transaction that states the caller's session, for the database to check.
    fn begin(&self, session: &str) -> impl Future<Output = Result<Self::Tx>> + Send;
}

/// Something a person deletes, with all that hangs from it.
#[derive(Clone, Copy, Debug)]
pub enum Doomed {
    Notebook,
    File,
    Note,
    Quiz,
}

impl Doomed {
    fn sql(self) -> &'static str {
        match self {
            Self::Notebook => "SELECT delete_notebook($1)",
            Self::File => "SELECT delete_source($1)",
            Self::Note => "SELECT delete_note($1)",
            Self::Quiz => "SELECT delete_quiz($1)",
        }
    }
}

pub trait Transaction: Send {
    fn commit(self) -> impl Future<Output = Result<()>> + Send;

    // Notebooks and files
    fn account(&mut self) -> impl Future<Output = Result<Option<Uuid>>> + Send;
    fn notebooks(&mut self) -> impl Future<Output = Result<Vec<Notebook>>> + Send;
    fn notebook(&mut self, id: Uuid) -> impl Future<Output = Result<Option<Notebook>>> + Send;
    fn has_notebook(&mut self, id: Uuid) -> impl Future<Output = Result<bool>> + Send;
    fn add_notebook(&mut self, account: Uuid, name: &str) -> impl Future<Output = Result<Uuid>> + Send;
    fn rename_notebook(&mut self, id: Uuid, name: &str) -> impl Future<Output = Result<()>> + Send;
    fn delete(&mut self, what: Doomed, id: Uuid) -> impl Future<Output = Result<()>> + Send;
    fn file(&mut self, id: Uuid) -> impl Future<Output = Result<Option<FileRow>>> + Send;
    fn files(&mut self, notebook: Uuid) -> impl Future<Output = Result<Vec<FileRow>>> + Send;
    fn change_file(&mut self, id: Uuid, change: &Retitle) -> impl Future<Output = Result<()>> + Send;
    fn start_upload(
        &mut self,
        notebook: Uuid,
        title: &str,
        media_type: &str,
    ) -> impl Future<Output = Result<Uuid>> + Send;
    fn abandon_upload(&mut self, id: Uuid) -> impl Future<Output = Result<()>> + Send;
    fn touch_upload(&mut self, id: Uuid) -> impl Future<Output = Result<()>> + Send;
    fn finish_upload(&mut self, id: Uuid, arrived: &Arrived) -> impl Future<Output = Result<Uuid>> + Send;
    fn finish_link(
        &mut self,
        id: Uuid,
        media_type: &str,
        arrived: &Arrived,
    ) -> impl Future<Output = Result<(Option<Uuid>, Uuid)>> + Send;
    fn picture_type(&mut self, id: Uuid) -> impl Future<Output = Result<Option<String>>> + Send;
    fn segments(&mut self, file: Uuid) -> impl Future<Output = Result<Vec<TextUnit>>> + Send;

    // Links
    fn start_link(&mut self, notebook: Uuid, url: &str, title: &str) -> impl Future<Output = Result<Uuid>> + Send;
    fn start_refresh(&mut self, link: Uuid) -> impl Future<Output = Result<Uuid>> + Send;
    fn link_url(&mut self, link: Uuid) -> impl Future<Output = Result<String>> + Send;

    // Conversations
    fn conversations(&mut self, notebook: Uuid) -> impl Future<Output = Result<Vec<Conversation>>> + Send;
    fn conversation(&mut self, id: Uuid) -> impl Future<Output = Result<Option<Conversation>>> + Send;
    fn add_conversation(&mut self, account: Uuid, notebook: Uuid) -> impl Future<Output = Result<Uuid>> + Send;
    fn rename_conversation(&mut self, id: Uuid, title: &str) -> impl Future<Output = Result<()>> + Send;
    fn delete_conversation(&mut self, id: Uuid) -> impl Future<Output = Result<u64>> + Send;
    fn any_ready(&mut self, notebook: Uuid) -> impl Future<Output = Result<bool>> + Send;
    fn next_seq(&mut self, conversation: Uuid) -> impl Future<Output = Result<i32>> + Send;
    fn messages(&mut self, conversation: Uuid, from_seq: i32) -> impl Future<Output = Result<Vec<MessageRow>>> + Send;
    fn citations(&mut self, conversation: Uuid, from_seq: i32) -> impl Future<Output = Result<Vec<Citation>>> + Send;
    fn take_numbers(&mut self, conversation: Uuid, title: &str) -> impl Future<Output = Result<Option<i32>>> + Send;
    fn insert_message(&mut self, at: Slot, message: NewMessage) -> impl Future<Output = Result<Uuid>> + Send;
    fn insert_citation(
        &mut self,
        at: Slot,
        message: Uuid,
        cited: NewCitation,
    ) -> impl Future<Output = Result<()>> + Send;

    // Notes
    fn notes(&mut self, notebook: Uuid) -> impl Future<Output = Result<Vec<Note>>> + Send;
    fn note(&mut self, id: Uuid) -> impl Future<Output = Result<Option<Note>>> + Send;
    fn create_note(
        &mut self,
        notebook: Uuid,
        title: &str,
        body: &str,
    ) -> impl Future<Output = Result<(Uuid, Uuid)>> + Send;
    fn save_note(&mut self, id: Uuid, title: &str, body: &str) -> impl Future<Output = Result<Option<Uuid>>> + Send;
    fn note_version(&mut self, version: Uuid, note: Uuid) -> impl Future<Output = Result<Option<VersionRow>>> + Send;

    // Quizzes
    fn quizzes(&mut self, notebook: Uuid) -> impl Future<Output = Result<Vec<Quiz>>> + Send;
    fn quiz(&mut self, id: Uuid) -> impl Future<Output = Result<Option<Quiz>>> + Send;
    fn create_quiz(
        &mut self,
        notebook: Uuid,
        wanted: &Wanted,
        title_chars: i32,
    ) -> impl Future<Output = Result<(Uuid, Uuid)>> + Send;
    fn sittings(&mut self, quiz: Uuid) -> impl Future<Output = Result<Vec<Sitting>>> + Send;
    fn begin_attempt(&mut self, quiz: Uuid) -> impl Future<Output = Result<Option<Uuid>>> + Send;
    fn attempt_quiz(&mut self, attempt: Uuid) -> impl Future<Output = Result<Option<(Uuid, String)>>> + Send;
    fn questions(&mut self, attempt: Uuid) -> impl Future<Output = Result<Vec<QuestionRow>>> + Send;
    fn quiz_citations(&mut self, attempt: Uuid) -> impl Future<Output = Result<Vec<Citation>>> + Send;
    fn option_count(&mut self, attempt: Uuid, question: Uuid) -> impl Future<Output = Result<Option<i32>>> + Send;
    fn respond(&mut self, attempt: Uuid, question: Uuid, choice: i32) -> impl Future<Output = Result<u64>> + Send;
}

#[derive(Clone)]
pub struct PgStore(pub PgPool);

impl Store for PgStore {
    type Tx = db::Tx;

    async fn begin(&self, session: &str) -> Result<db::Tx> {
        db::as_session(&self.0, session).await
    }
}

const NOTEBOOK: &str = "SELECT id, name, created_at AS created FROM notebook";

/// A later copy of the same link, once it has arrived. One that could not be read replaces nothing.
const NEWER: &str = "EXISTS (SELECT 1 FROM source n WHERE n.link_id = s.link_id
    AND n.created_at > s.created_at AND n.status NOT IN ('uploading', 'failed'))";

/// A copy that could not be read, of a link with one that is read or being read.
const PASSED_OVER: &str = "(s.status = 'failed' AND EXISTS (SELECT 1 FROM source n
    WHERE n.link_id = s.link_id AND n.status IN ('queued', 'processing', 'ready')))";

/// Why the link's last refresh failed, and whether any of its copies can be searched.
const OF_THE_LINK: &str = "(SELECT n.error FROM source n WHERE n.link_id = s.link_id
        AND n.created_at > s.created_at AND n.status = 'failed'
        ORDER BY n.created_at DESC LIMIT 1) AS refresh_error,
    EXISTS (SELECT 1 FROM source n JOIN chunk c ON c.source_id = n.id
        WHERE n.link_id = s.link_id AND n.status = 'ready') AS searchable";

const FILE: &str = "SELECT s.id, s.notebook_id, s.title, s.label, s.media_type, s.size_bytes, s.status, s.error,
    s.notice, s.pages, coalesce(j.parsed, false) AS parsed, coalesce(j.chunks_total, 0) AS chunks_total,
    coalesce(j.chunks_embedded, 0) AS chunks_embedded, s.created_at, s.link_id, l.url,
    (SELECT count(*) FROM picture p WHERE p.source_id = s.id AND p.state = 'pending') AS pictures_pending";

const FROM: &str = "FROM source s LEFT JOIN job j ON j.source_id = s.id LEFT JOIN link l ON l.id = s.link_id";

const CONVERSATION: &str = "SELECT id, notebook_id AS notebook, title, created_at AS created FROM conversation";

const MESSAGES: &str =
    "SELECT id, role, outcome, body, created_at FROM message WHERE conversation_id = $1 AND seq >= $2 ORDER BY seq";

const CITATIONS: &str = "SELECT c.message_id, c.number, c.source_id AS file, v.note_id AS note,
    c.note_version_id AS version, c.source_title AS title, c.location, c.picture_id AS picture
    FROM citation c JOIN message m ON m.id = c.message_id
    LEFT JOIN note_version v ON v.id = c.note_version_id
    WHERE m.conversation_id = $1 AND m.seq >= $2 ORDER BY c.number";

const TAKE_NUMBERS: &str =
    "UPDATE conversation SET next_seq = next_seq + 2, title = coalesce(title, $2) WHERE id = $1 RETURNING next_seq - 2";

const INSERT_MESSAGE: &str = "INSERT INTO message (account_id, notebook_id, conversation_id, seq, role, outcome, body)
    VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id";

const INSERT_CITATION: &str = "INSERT INTO citation
    (account_id, notebook_id, message_id, number, source_id, note_version_id, source_title, location, picture_id)
    VALUES ($1, $2, $3, $4, $5, $6, '', $7, $8)";

const NOTE_COLUMNS: &str = "SELECT n.id, n.notebook_id AS notebook, n.title, v.id AS version,
    CASE WHEN v.ready THEN 'ready' WHEN v.error IS NOT NULL THEN 'failed' ELSE 'processing' END AS status,
    v.error, n.updated_at AS updated,";

const NOTE_FROM: &str = "FROM note n JOIN note_version v ON v.id = n.current_version";

const VERSION: &str =
    "SELECT n.title, v.body, v.created_at AS created, v.id IS DISTINCT FROM n.current_version AS newer
    FROM note_version v JOIN note n ON n.id = v.note_id WHERE v.id = $1 AND n.id = $2";

const QUIZ: &str = "SELECT q.id, q.title, q.requested,
    (SELECT count(*) FROM quiz_question x WHERE x.quiz_id = q.id) AS questions,
    q.status, q.error, q.created_at AS created FROM quiz q";

const CREATE_QUIZ: &str = "SELECT quiz_id, job_id FROM create_quiz($1, $2, $3, $4, $5, $6)";

const SITTINGS: &str = "SELECT a.id, count(r.question_id) AS answered,
    count(*) FILTER (WHERE r.choice = q.correct) AS correct, a.created_at AS created
    FROM quiz_attempt a LEFT JOIN quiz_response r ON r.attempt_id = a.id
    LEFT JOIN quiz_question q ON q.id = r.question_id
    WHERE a.quiz_id = $1 GROUP BY a.id ORDER BY a.created_at DESC";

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
const QUIZ_CITATIONS: &str = "SELECT c.question_id AS message_id, c.number, c.source_id AS file, v.note_id AS note,
    c.note_version_id AS version, c.source_title AS title, c.location, NULL::uuid AS picture
    FROM quiz_citation c JOIN quiz_response r ON r.question_id = c.question_id AND r.attempt_id = $1
    LEFT JOIN note_version v ON v.id = c.note_version_id ORDER BY c.number";

const BEGIN: &str = "INSERT INTO quiz_attempt (account_id, notebook_id, quiz_id)
    SELECT account_id, notebook_id, id FROM quiz WHERE id = $1 AND status = 'ready' RETURNING id";

const OPTIONS: &str = "SELECT cardinality(q.options) FROM quiz_attempt a
    JOIN quiz_question q ON q.quiz_id = a.quiz_id WHERE a.id = $1 AND q.id = $2";

const RESPOND: &str = "INSERT INTO quiz_response (account_id, notebook_id, quiz_id, attempt_id, question_id, choice)
    SELECT account_id, notebook_id, quiz_id, id, $2, $3 FROM quiz_attempt WHERE id = $1 ON CONFLICT DO NOTHING";

fn files_where(condition: &str) -> String {
    format!("{FILE}, {NEWER} AS newer, {OF_THE_LINK} {FROM} WHERE {condition}")
}

impl Transaction for db::Tx {
    async fn commit(self) -> Result<()> {
        Ok(sqlx::Transaction::commit(self).await?)
    }

    async fn account(&mut self) -> Result<Option<Uuid>> {
        let (id,): (Option<Uuid>,) = sqlx::query_as("SELECT current_account()").fetch_one(&mut **self).await?;
        Ok(id)
    }

    async fn notebooks(&mut self) -> Result<Vec<Notebook>> {
        let sql = sqlx::AssertSqlSafe(format!("{NOTEBOOK} ORDER BY created_at DESC"));
        Ok(sqlx::query_as(sql).fetch_all(&mut **self).await?)
    }

    async fn notebook(&mut self, id: Uuid) -> Result<Option<Notebook>> {
        let sql = sqlx::AssertSqlSafe(format!("{NOTEBOOK} WHERE id = $1"));
        Ok(sqlx::query_as(sql).bind(id).fetch_optional(&mut **self).await?)
    }

    async fn has_notebook(&mut self, id: Uuid) -> Result<bool> {
        let found: Option<(i32,)> =
            sqlx::query_as("SELECT 1 FROM notebook WHERE id = $1").bind(id).fetch_optional(&mut **self).await?;
        Ok(found.is_some())
    }

    async fn add_notebook(&mut self, account: Uuid, name: &str) -> Result<Uuid> {
        let (id,): (Uuid,) = sqlx::query_as("INSERT INTO notebook (account_id, name) VALUES ($1, $2) RETURNING id")
            .bind(account)
            .bind(name)
            .fetch_one(&mut **self)
            .await?;
        Ok(id)
    }

    async fn rename_notebook(&mut self, id: Uuid, name: &str) -> Result<()> {
        let query = sqlx::query("UPDATE notebook SET name = $2 WHERE id = $1").bind(id).bind(name);
        query.execute(&mut **self).await?;
        Ok(())
    }

    async fn delete(&mut self, what: Doomed, id: Uuid) -> Result<()> {
        sqlx::query(what.sql()).bind(id).execute(&mut **self).await?;
        Ok(())
    }

    async fn file(&mut self, id: Uuid) -> Result<Option<FileRow>> {
        let sql = sqlx::AssertSqlSafe(files_where("s.id = $1"));
        Ok(sqlx::query_as(sql).bind(id).fetch_optional(&mut **self).await?)
    }

    async fn files(&mut self, notebook: Uuid) -> Result<Vec<FileRow>> {
        // A link is listed once, as its latest copy, where it was added.
        let listed = files_where(&format!(
            "s.notebook_id = $1 AND s.status <> 'uploading' AND NOT {NEWER} AND NOT {PASSED_OVER}"
        ));
        let sql = sqlx::AssertSqlSafe(format!("{listed} ORDER BY coalesce(l.created_at, s.created_at)"));
        Ok(sqlx::query_as(sql).bind(notebook).fetch_all(&mut **self).await?)
    }

    async fn change_file(&mut self, id: Uuid, change: &Retitle) -> Result<()> {
        let query = sqlx::query(
            "UPDATE source SET title = coalesce($2, title), label = CASE WHEN $3 THEN $4 ELSE label END WHERE id = $1",
        );
        let query = query.bind(id).bind(&change.title).bind(change.relabel).bind(&change.label);
        query.execute(&mut **self).await?;
        Ok(())
    }

    async fn start_upload(&mut self, notebook: Uuid, title: &str, media_type: &str) -> Result<Uuid> {
        let start = sqlx::query_as("SELECT start_upload($1, $2, $3)").bind(notebook).bind(title).bind(media_type);
        let (id,): (Uuid,) = start.fetch_one(&mut **self).await?;
        Ok(id)
    }

    async fn abandon_upload(&mut self, id: Uuid) -> Result<()> {
        let query = sqlx::query("DELETE FROM source WHERE id = $1 AND status = 'uploading'").bind(id);
        query.execute(&mut **self).await?;
        Ok(())
    }

    async fn touch_upload(&mut self, id: Uuid) -> Result<()> {
        let query = sqlx::query("UPDATE source SET touched_at = now() WHERE id = $1 AND status = 'uploading'").bind(id);
        query.execute(&mut **self).await?;
        Ok(())
    }

    async fn finish_upload(&mut self, id: Uuid, arrived: &Arrived) -> Result<Uuid> {
        let query = sqlx::query_as("SELECT finish_upload($1, $2, $3, $4)").bind(id).bind(&arrived.hash);
        let query = query.bind(arrived.size).bind(yn_core::log::request_id());
        let (job,): (Uuid,) = query.fetch_one(&mut **self).await?;
        Ok(job)
    }

    async fn finish_link(&mut self, id: Uuid, media_type: &str, arrived: &Arrived) -> Result<(Option<Uuid>, Uuid)> {
        let finish = "SELECT job_id, source_id FROM finish_link($1, $2, $3, $4, $5)";
        let query = sqlx::query_as(finish).bind(id).bind(media_type).bind(&arrived.hash);
        let query = query.bind(arrived.size).bind(yn_core::log::request_id());
        Ok(query.fetch_one(&mut **self).await?)
    }

    async fn picture_type(&mut self, id: Uuid) -> Result<Option<String>> {
        let find = "SELECT media_type FROM picture WHERE id = $1 AND media_type IS NOT NULL";
        let found: Option<(String,)> = sqlx::query_as(find).bind(id).fetch_optional(&mut **self).await?;
        Ok(found.map(|(media_type,)| media_type))
    }

    async fn segments(&mut self, file: Uuid) -> Result<Vec<TextUnit>> {
        let units = "SELECT location, body AS text FROM segment WHERE source_id = $1 ORDER BY unit";
        Ok(sqlx::query_as(units).bind(file).fetch_all(&mut **self).await?)
    }

    async fn start_link(&mut self, notebook: Uuid, url: &str, title: &str) -> Result<Uuid> {
        let query = sqlx::query_as("SELECT start_link($1, $2, $3)").bind(notebook).bind(url).bind(title);
        let (id,): (Uuid,) = query.fetch_one(&mut **self).await?;
        Ok(id)
    }

    async fn start_refresh(&mut self, link: Uuid) -> Result<Uuid> {
        let (id,): (Uuid,) = sqlx::query_as("SELECT start_refresh($1)").bind(link).fetch_one(&mut **self).await?;
        Ok(id)
    }

    async fn link_url(&mut self, link: Uuid) -> Result<String> {
        let query = sqlx::query_as("SELECT url FROM link WHERE id = $1").bind(link);
        let (url,): (String,) = query.fetch_one(&mut **self).await?;
        Ok(url)
    }

    async fn conversations(&mut self, notebook: Uuid) -> Result<Vec<Conversation>> {
        let sql = format!("{CONVERSATION} WHERE notebook_id = $1 ORDER BY created_at DESC");
        Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(notebook).fetch_all(&mut **self).await?)
    }

    async fn conversation(&mut self, id: Uuid) -> Result<Option<Conversation>> {
        let sql = sqlx::AssertSqlSafe(format!("{CONVERSATION} WHERE id = $1"));
        Ok(sqlx::query_as(sql).bind(id).fetch_optional(&mut **self).await?)
    }

    async fn add_conversation(&mut self, account: Uuid, notebook: Uuid) -> Result<Uuid> {
        let (id,): (Uuid,) =
            sqlx::query_as("INSERT INTO conversation (account_id, notebook_id) VALUES ($1, $2) RETURNING id")
                .bind(account)
                .bind(notebook)
                .fetch_one(&mut **self)
                .await?;
        Ok(id)
    }

    async fn rename_conversation(&mut self, id: Uuid, title: &str) -> Result<()> {
        let query = sqlx::query("UPDATE conversation SET title = $2 WHERE id = $1").bind(id).bind(title);
        query.execute(&mut **self).await?;
        Ok(())
    }

    async fn delete_conversation(&mut self, id: Uuid) -> Result<u64> {
        let done = sqlx::query("DELETE FROM conversation WHERE id = $1").bind(id).execute(&mut **self).await?;
        Ok(done.rows_affected())
    }

    async fn any_ready(&mut self, notebook: Uuid) -> Result<bool> {
        let ready = "SELECT EXISTS (SELECT 1 FROM source WHERE notebook_id = $1 AND status = 'ready')
    OR EXISTS (SELECT 1 FROM note n JOIN note_version v ON v.id = n.current_version
               WHERE n.notebook_id = $1 AND v.ready)";
        let (any,): (bool,) = sqlx::query_as(ready).bind(notebook).fetch_one(&mut **self).await?;
        Ok(any)
    }

    async fn next_seq(&mut self, conversation: Uuid) -> Result<i32> {
        let next = "SELECT next_seq FROM conversation WHERE id = $1";
        let (next,): (i32,) = sqlx::query_as(next).bind(conversation).fetch_one(&mut **self).await?;
        Ok(next)
    }

    async fn messages(&mut self, conversation: Uuid, from_seq: i32) -> Result<Vec<MessageRow>> {
        Ok(sqlx::query_as(MESSAGES).bind(conversation).bind(from_seq).fetch_all(&mut **self).await?)
    }

    async fn citations(&mut self, conversation: Uuid, from_seq: i32) -> Result<Vec<Citation>> {
        Ok(sqlx::query_as(CITATIONS).bind(conversation).bind(from_seq).fetch_all(&mut **self).await?)
    }

    async fn take_numbers(&mut self, conversation: Uuid, title: &str) -> Result<Option<i32>> {
        let row: Option<(i32,)> =
            sqlx::query_as(TAKE_NUMBERS).bind(conversation).bind(title).fetch_optional(&mut **self).await?;
        Ok(row.map(|(seq,)| seq))
    }

    async fn insert_message(&mut self, at: Slot, message: NewMessage) -> Result<Uuid> {
        let query =
            sqlx::query_as(INSERT_MESSAGE).bind(at.account).bind(at.notebook).bind(at.conversation).bind(at.seq);
        let query = query.bind(message.role).bind(message.outcome).bind(sqlx::types::Json(message.body));
        let (id,): (Uuid,) = query.fetch_one(&mut **self).await?;
        Ok(id)
    }

    async fn insert_citation(&mut self, at: Slot, message: Uuid, cited: NewCitation) -> Result<()> {
        let query = sqlx::query(INSERT_CITATION).bind(at.account).bind(at.notebook).bind(message);
        let query = query.bind(cited.number).bind(cited.file).bind(cited.version);
        query.bind(sqlx::types::Json(&cited.location)).bind(cited.picture).execute(&mut **self).await?;
        Ok(())
    }

    async fn notes(&mut self, notebook: Uuid) -> Result<Vec<Note>> {
        let which = "WHERE n.notebook_id = $1 ORDER BY n.created_at, n.id";
        let sql = sqlx::AssertSqlSafe(format!("{NOTE_COLUMNS} NULL::text AS body {NOTE_FROM} {which}"));
        Ok(sqlx::query_as(sql).bind(notebook).fetch_all(&mut **self).await?)
    }

    async fn note(&mut self, id: Uuid) -> Result<Option<Note>> {
        let sql = sqlx::AssertSqlSafe(format!("{NOTE_COLUMNS} v.body {NOTE_FROM} WHERE n.id = $1"));
        Ok(sqlx::query_as(sql).bind(id).fetch_optional(&mut **self).await?)
    }

    async fn create_note(&mut self, notebook: Uuid, title: &str, body: &str) -> Result<(Uuid, Uuid)> {
        let make = "SELECT note_id, job_id FROM create_note($1, $2, $3, $4)";
        let query = sqlx::query_as(make).bind(notebook).bind(title).bind(body).bind(yn_core::log::request_id());
        Ok(query.fetch_one(&mut **self).await?)
    }

    async fn save_note(&mut self, id: Uuid, title: &str, body: &str) -> Result<Option<Uuid>> {
        let query = sqlx::query_as("SELECT save_note($1, $2, $3, $4)").bind(id).bind(title).bind(body);
        let (job,): (Option<Uuid>,) = query.bind(yn_core::log::request_id()).fetch_one(&mut **self).await?;
        Ok(job)
    }

    async fn note_version(&mut self, version: Uuid, note: Uuid) -> Result<Option<VersionRow>> {
        Ok(sqlx::query_as(VERSION).bind(version).bind(note).fetch_optional(&mut **self).await?)
    }

    async fn quizzes(&mut self, notebook: Uuid) -> Result<Vec<Quiz>> {
        let sql = sqlx::AssertSqlSafe(format!("{QUIZ} WHERE q.notebook_id = $1 ORDER BY q.created_at DESC"));
        Ok(sqlx::query_as(sql).bind(notebook).fetch_all(&mut **self).await?)
    }

    async fn quiz(&mut self, id: Uuid) -> Result<Option<Quiz>> {
        let sql = sqlx::AssertSqlSafe(format!("{QUIZ} WHERE q.id = $1"));
        Ok(sqlx::query_as(sql).bind(id).fetch_optional(&mut **self).await?)
    }

    async fn create_quiz(&mut self, notebook: Uuid, wanted: &Wanted, title_chars: i32) -> Result<(Uuid, Uuid)> {
        let query =
            sqlx::query_as(CREATE_QUIZ).bind(notebook).bind(&wanted.files).bind(&wanted.notes).bind(wanted.count);
        let query = query.bind(title_chars).bind(yn_core::log::request_id());
        Ok(query.fetch_one(&mut **self).await?)
    }

    async fn sittings(&mut self, quiz: Uuid) -> Result<Vec<Sitting>> {
        Ok(sqlx::query_as(SITTINGS).bind(quiz).fetch_all(&mut **self).await?)
    }

    async fn begin_attempt(&mut self, quiz: Uuid) -> Result<Option<Uuid>> {
        let made: Option<(Uuid,)> = sqlx::query_as(BEGIN).bind(quiz).fetch_optional(&mut **self).await?;
        Ok(made.map(|(id,)| id))
    }

    async fn attempt_quiz(&mut self, attempt: Uuid) -> Result<Option<(Uuid, String)>> {
        let find = "SELECT q.id, q.title FROM quiz_attempt a JOIN quiz q ON q.id = a.quiz_id WHERE a.id = $1";
        Ok(sqlx::query_as(find).bind(attempt).fetch_optional(&mut **self).await?)
    }

    async fn questions(&mut self, attempt: Uuid) -> Result<Vec<QuestionRow>> {
        Ok(sqlx::query_as(QUESTIONS).bind(attempt).fetch_all(&mut **self).await?)
    }

    async fn quiz_citations(&mut self, attempt: Uuid) -> Result<Vec<Citation>> {
        Ok(sqlx::query_as(QUIZ_CITATIONS).bind(attempt).fetch_all(&mut **self).await?)
    }

    async fn option_count(&mut self, attempt: Uuid, question: Uuid) -> Result<Option<i32>> {
        let found: Option<(i32,)> =
            sqlx::query_as(OPTIONS).bind(attempt).bind(question).fetch_optional(&mut **self).await?;
        Ok(found.map(|(options,)| options))
    }

    async fn respond(&mut self, attempt: Uuid, question: Uuid, choice: i32) -> Result<u64> {
        let query = sqlx::query(RESPOND).bind(attempt).bind(question).bind(choice);
        Ok(query.execute(&mut **self).await?.rows_affected())
    }
}
