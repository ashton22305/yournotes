//! api: conversations and answers. A question, its answer and its citations are saved together,
//! or nothing is.

use super::api::Api;
use super::content::find_notebook;
use crate::answer::{self, Question, Search, Stage};
use crate::db::{self, Tx};
use crate::error::{Dependency, Error, Result};
use crate::grounding::{Claim, Doc, Kind, Outcome, Place, Refusal, VerifiedAnswer};
use crate::llm::{Chat, ChatReply, ChatRequest};
use crate::location::Location;
use crate::web::{Body, REQUEST_ID_HEADER, SESSION_COOKIE, Session, clean_line};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::get;
use axum::{Json, Router};
use futures::Stream;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

pub fn routes() -> Router<Arc<Api>> {
    Router::new()
        .route("/api/notebooks/{id}/conversations", get(list).post(add))
        .route("/api/conversations/{id}", get(one).patch(rename).delete(remove))
        .route("/api/conversations/{id}/messages", get(messages).post(ask))
}

#[derive(Serialize, sqlx::FromRow)]
struct Conversation {
    id: Uuid,
    notebook: Uuid,
    title: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    created: time::OffsetDateTime,
}

const CONVERSATION: &str = "SELECT id, notebook_id AS notebook, title, created_at AS created FROM conversation";

async fn read(tx: &mut Tx, id: Uuid) -> Result<Conversation> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!("{CONVERSATION} WHERE id = $1")))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(Error::not_found)
}

async fn list(
    State(app): State<Arc<Api>>,
    Session(token): Session,
    Path(notebook): Path<Uuid>,
) -> Result<Json<Vec<Conversation>>> {
    let mut tx = db::as_session(&app.db, &token).await?;
    app.signed_in(&mut tx).await?;
    find_notebook(&mut tx, notebook).await?;
    let rows =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{CONVERSATION} WHERE notebook_id = $1 ORDER BY created_at DESC")))
            .bind(notebook)
            .fetch_all(&mut *tx)
            .await?;
    Ok(Json(rows))
}

async fn add(
    State(app): State<Arc<Api>>,
    Session(token): Session,
    Path(notebook): Path<Uuid>,
) -> Result<(StatusCode, Json<Conversation>)> {
    let mut tx = db::as_session(&app.db, &token).await?;
    let me = app.signed_in(&mut tx).await?;
    find_notebook(&mut tx, notebook).await?;
    let (id,): (Uuid,) =
        sqlx::query_as("INSERT INTO conversation (account_id, notebook_id) VALUES ($1, $2) RETURNING id")
            .bind(me)
            .bind(notebook)
            .fetch_one(&mut *tx)
            .await?;
    let made = read(&mut tx, id).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(made)))
}

async fn one(State(app): State<Arc<Api>>, Session(token): Session, Path(id): Path<Uuid>) -> Result<Json<Conversation>> {
    let mut tx = db::as_session(&app.db, &token).await?;
    app.signed_in(&mut tx).await?;
    Ok(Json(read(&mut tx, id).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Titled {
    title: String,
}

async fn rename(
    State(app): State<Arc<Api>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
    Body(body): Body<Titled>,
) -> Result<Json<Conversation>> {
    let title = clean_line(&body.title, app.limits.name_chars)?;
    let mut tx = db::as_session(&app.db, &token).await?;
    app.signed_in(&mut tx).await?;
    sqlx::query("UPDATE conversation SET title = $2 WHERE id = $1").bind(id).bind(title).execute(&mut *tx).await?;
    let renamed = read(&mut tx, id).await?;
    tx.commit().await?;
    Ok(Json(renamed))
}

async fn remove(State(app): State<Arc<Api>>, Session(token): Session, Path(id): Path<Uuid>) -> Result<StatusCode> {
    let mut tx = db::as_session(&app.db, &token).await?;
    app.signed_in(&mut tx).await?;
    let done = sqlx::query("DELETE FROM conversation WHERE id = $1").bind(id).execute(&mut *tx).await?;
    if done.rows_affected() == 0 {
        return Err(Error::not_found());
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// What `message.body` holds. Citations are rows of their own.
#[derive(Serialize, Deserialize, Default)]
struct Stored {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(default)]
    claims: Vec<StoredClaim>,
    #[serde(default)]
    refusal: Option<Refusal>,
    #[serde(default)]
    incomplete: bool,
}

#[derive(Serialize, Deserialize)]
struct StoredClaim {
    id: String,
    text: String,
    kind: Kind,
    steps: Vec<String>,
    citations: Vec<usize>,
}

#[derive(Serialize, sqlx::FromRow)]
struct Citation {
    #[serde(skip)]
    message_id: Uuid,
    number: i32,
    file: Option<Uuid>,
    note: Option<Uuid>,
    version: Option<Uuid>,
    title: String,
    location: sqlx::types::Json<Location>,
}

#[derive(Serialize)]
struct Message {
    id: Uuid,
    role: String,
    text: Option<String>,
    outcome: Option<String>,
    refusal: Option<Refusal>,
    claims: Vec<StoredClaim>,
    citations: Vec<serde_json::Value>,
    incomplete: bool,
    #[serde(with = "time::serde::rfc3339")]
    created: time::OffsetDateTime,
}

type MessageRow = (Uuid, String, Option<String>, sqlx::types::Json<Stored>, time::OffsetDateTime);

const MESSAGES: &str =
    "SELECT id, role, outcome, body, created_at FROM message WHERE conversation_id = $1 AND seq >= $2 ORDER BY seq";
const CITATIONS: &str = "SELECT c.message_id, c.number, c.source_id AS file, v.note_id AS note,
    c.note_version_id AS version, c.source_title AS title, c.location
    FROM citation c JOIN message m ON m.id = c.message_id
    LEFT JOIN note_version v ON v.id = c.note_version_id
    WHERE m.conversation_id = $1 AND m.seq >= $2 ORDER BY c.number";

fn shown(c: &Citation) -> serde_json::Value {
    let note = c.note.zip(c.version).map(|(id, version)| json!({"id": id, "version": version}));
    json!({"number": c.number, "file": c.file, "note": note, "title": c.title, "location": c.location.0})
}

fn citations_of(id: Uuid, citations: &[Citation]) -> Vec<serde_json::Value> {
    citations.iter().filter(|c| c.message_id == id).map(shown).collect()
}

fn to_message(row: MessageRow, citations: &[Citation]) -> Message {
    let (id, role, outcome, sqlx::types::Json(body), created) = row;
    let citations = citations_of(id, citations);
    Message {
        id,
        role,
        text: body.text,
        outcome,
        refusal: body.refusal,
        claims: body.claims,
        citations,
        incomplete: body.incomplete,
        created,
    }
}

async fn read_messages(tx: &mut Tx, conversation: Uuid, from_seq: i32) -> Result<Vec<Message>> {
    let rows: Vec<MessageRow> = sqlx::query_as(MESSAGES).bind(conversation).bind(from_seq).fetch_all(&mut **tx).await?;
    let found = sqlx::query_as(CITATIONS).bind(conversation).bind(from_seq).fetch_all(&mut **tx).await?;
    let citations: Vec<Citation> = found;
    Ok(rows.into_iter().map(|row| to_message(row, &citations)).collect())
}

async fn messages(
    State(app): State<Arc<Api>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<Message>>> {
    let mut tx = db::as_session(&app.db, &token).await?;
    app.signed_in(&mut tx).await?;
    read(&mut tx, id).await?;
    Ok(Json(read_messages(&mut tx, id, 0).await?))
}

/// The gateway, called with the user's session: it decides which model that means.
struct Model {
    http: reqwest::Client,
    url: String,
    session: String,
    request_id: String,
}

impl Model {
    fn of(app: &Api, token: &str) -> Self {
        let request_id = crate::log::request_id();
        Self { http: app.http.clone(), url: app.gateway_url.clone(), session: token.to_owned(), request_id }
    }

    async fn send<T: serde::de::DeserializeOwned>(&self, request: reqwest::RequestBuilder) -> Result<T> {
        let down = || Error::unavailable(Dependency::Gateway);
        let response = request
            .header("cookie", format!("{SESSION_COOKIE}={}", self.session))
            .header(REQUEST_ID_HEADER, &self.request_id)
            .send()
            .await
            .map_err(|_| down())?;
        if response.status().is_success() {
            return response.json().await.map_err(|_| down());
        }
        Err(response.json::<Error>().await.unwrap_or_else(|_| down()))
    }

    async fn context_size(&self) -> Result<usize> {
        #[derive(Deserialize)]
        struct Info {
            context_size: usize,
        }
        let info: Info = self.send(self.http.get(format!("{}/internal/model", self.url))).await?;
        Ok(info.context_size)
    }
}

impl Chat for Model {
    async fn chat(&self, request: ChatRequest) -> Result<ChatReply> {
        self.send(self.http.post(format!("{}/internal/chat", self.url)).json(&request)).await
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ask {
    question: String,
}

struct Ready {
    notebook: Uuid,
    history: Vec<String>,
}

/// The first message number to read back: the last `keep` before the next one.
fn history_start(next: i32, keep: i64) -> i32 {
    next - keep as i32
}

/// Only ready files and notes are searched; the others are left out without a word.
async fn any_ready(tx: &mut Tx, notebook: Uuid) -> Result<bool> {
    let ready = "SELECT EXISTS (SELECT 1 FROM source WHERE notebook_id = $1 AND status = 'ready')
        OR EXISTS (SELECT 1 FROM note n JOIN note_version v ON v.id = n.current_version
                   WHERE n.notebook_id = $1 AND v.ready)";
    let (any,): (bool,) = sqlx::query_as(ready).bind(notebook).fetch_one(&mut **tx).await?;
    Ok(any)
}

/// An earlier message as the model is shown it, cut short.
fn history_line(m: Message, chars: usize) -> Option<String> {
    let text = m.text.unwrap_or_else(|| m.claims.iter().map(|c| c.text.as_str()).collect::<Vec<_>>().join(" "));
    (!text.is_empty()).then(|| format!("{}: {}", m.role, text.chars().take(chars).collect::<String>()))
}

/// Everything that can refuse a question before any work is done.
async fn prepare(app: &Api, token: &str, conversation: Uuid) -> Result<Ready> {
    let mut tx = db::as_session(&app.db, token).await?;
    app.signed_in(&mut tx).await?;
    let notebook = read(&mut tx, conversation).await?.notebook;
    if !any_ready(&mut tx, notebook).await? {
        return Err(Error::conflict("Add a file or a note, or wait for one to be ready, before asking."));
    }
    let next = "SELECT next_seq FROM conversation WHERE id = $1";
    let (next,): (i32,) = sqlx::query_as(next).bind(conversation).fetch_one(&mut *tx).await?;
    let from = history_start(next, app.limits.history_messages);
    let recent = read_messages(&mut tx, conversation, from).await?;
    let history = recent.into_iter().filter_map(|m| history_line(m, app.limits.history_chars)).collect();
    Ok(Ready { notebook, history })
}

/// The conversation a question is asked in, and the question.
struct Exchange<'a> {
    conversation: Uuid,
    notebook: Uuid,
    question: &'a str,
}

/// Where one message goes: whose it is and its place in the conversation.
#[derive(Clone, Copy)]
struct Slot {
    account: Uuid,
    notebook: Uuid,
    conversation: Uuid,
    seq: i32,
}

const TAKE_NUMBERS: &str =
    "UPDATE conversation SET next_seq = next_seq + 2, title = coalesce(title, $2) WHERE id = $1 RETURNING next_seq - 2";
const INSERT_MESSAGE: &str = "INSERT INTO message (account_id, notebook_id, conversation_id, seq, role, outcome, body)
    VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id";
const INSERT_CITATION: &str = "INSERT INTO citation
    (account_id, notebook_id, message_id, number, source_id, note_version_id, source_title, location)
    VALUES ($1, $2, $3, $4, $5, $6, '', $7)";

fn title_of(question: &str, chars: usize) -> String {
    question.lines().next().unwrap_or(question).chars().take(chars).collect()
}

async fn take_numbers(tx: &mut Tx, conversation: Uuid, title: String) -> Result<i32> {
    let row: Option<(i32,)> =
        sqlx::query_as(TAKE_NUMBERS).bind(conversation).bind(title).fetch_optional(&mut **tx).await?;
    Ok(row.ok_or_else(Error::not_found)?.0)
}

fn stored_claim(c: &Claim) -> StoredClaim {
    StoredClaim {
        id: c.id.clone(),
        text: c.text.clone(),
        kind: c.kind,
        steps: c.steps.clone(),
        citations: c.citations.clone(),
    }
}

fn stored_answer(answer: &VerifiedAnswer) -> Stored {
    let claims = answer.claims().iter().map(stored_claim).collect();
    Stored { text: None, claims, refusal: answer.refusal(), incomplete: answer.incomplete() }
}

fn outcome_name(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Answered => "answered",
        Outcome::Partial => "partial",
        Outcome::NotInMaterial => "not_in_material",
    }
}

async fn insert_message(tx: &mut Tx, at: Slot, role: &str, outcome: Option<&str>, body: Stored) -> Result<Uuid> {
    let query = sqlx::query_as(INSERT_MESSAGE).bind(at.account).bind(at.notebook).bind(at.conversation).bind(at.seq);
    let (id,): (Uuid,) = query.bind(role).bind(outcome).bind(sqlx::types::Json(body)).fetch_one(&mut **tx).await?;
    Ok(id)
}

/// The database checks each file is still ready and in this notebook, and takes its title.
async fn insert_citations(tx: &mut Tx, at: Slot, message: Uuid, places: &[Place]) -> Result<()> {
    for (n, place) in places.iter().enumerate() {
        let (file, version) = match place.doc {
            Doc::File(id) => (Some(id), None),
            Doc::Note(id) => (None, Some(id)),
        };
        let query = sqlx::query(INSERT_CITATION).bind(at.account).bind(at.notebook).bind(message);
        let query = query.bind(n as i32 + 1).bind(file).bind(version);
        query.bind(sqlx::types::Json(&place.location)).execute(&mut **tx).await?;
    }
    Ok(())
}

/// Saves both messages and the citations in one transaction, or nothing.
async fn save(app: &Api, token: &str, asked: &Exchange<'_>, answer: &VerifiedAnswer) -> Result<Vec<Message>> {
    let mut tx = db::as_session(&app.db, token).await?;
    let account = app.signed_in(&mut tx).await?;
    // Taking the numbers locks the conversation, so exchanges never interleave.
    let title = title_of(asked.question, app.limits.title_chars);
    let seq = take_numbers(&mut tx, asked.conversation, title).await?;
    let question = Slot { account, notebook: asked.notebook, conversation: asked.conversation, seq };
    let text = Stored { text: Some(asked.question.to_owned()), ..Stored::default() };
    insert_message(&mut tx, question, "user", None, text).await?;
    let reply = Slot { seq: seq + 1, ..question };
    let outcome = outcome_name(answer.outcome());
    let message = insert_message(&mut tx, reply, "assistant", Some(outcome), stored_answer(answer)).await?;
    insert_citations(&mut tx, reply, message, answer.citations()).await?;
    let saved = read_messages(&mut tx, asked.conversation, seq).await?;
    tx.commit().await?;
    Ok(saved)
}

/// What a client is told when an event cannot be written.
const UNWRITABLE: &str = r#"{"code":"internal","message":"Something went wrong."}"#;

fn event(name: &str, data: &impl Serialize) -> Event {
    let fallback = || Event::default().event("error").data(UNWRITABLE);
    Event::default().event(name).json_data(data).unwrap_or_else(|_| fallback())
}

fn check_question(question: &str, max: usize) -> Result<()> {
    if question.is_empty() || question.chars().count() > max || question.contains('\0') {
        return Err(Error::invalid(format!("Ask a question of 1 to {max} characters.")));
    }
    Ok(())
}

/// One question being answered in the background, as the browser watches.
struct Turn {
    app: Arc<Api>,
    token: String,
    conversation: Uuid,
    ready: Ready,
    question: String,
    model: Model,
    context: usize,
}

impl Turn {
    async fn run(&self, events: &tokio::sync::mpsc::UnboundedSender<Event>) -> Result<Vec<Message>> {
        let progress = |stage: Stage, count: Option<usize>| {
            events.send(event("progress", &json!({"stage": stage, "count": count}))).ok();
        };
        let search = Search { db: &self.app.db, embedder: &self.app.embedder, limits: &self.app.limits };
        let (notebook, history) = (self.ready.notebook, self.ready.history.clone());
        let asked = Question { session: &self.token, notebook, text: &self.question, history };
        let found = answer::answer(&search, &self.model, self.context, asked, progress).await?;
        let exchange = Exchange { conversation: self.conversation, notebook, question: &self.question };
        save(&self.app, &self.token, &exchange, &found).await
    }

    /// Under the limit after which Azure closes the request. Past it, nothing is saved.
    async fn finish(self, events: tokio::sync::mpsc::UnboundedSender<Event>) {
        let limit = Duration::from_secs(self.app.limits.answer_seconds);
        let result = tokio::select! {
            r = tokio::time::timeout(limit, self.run(&events)) => r.unwrap_or_else(|_| Err(Error::too_slow())),
            // The browser went away: stop, saving nothing.
            () = events.closed() => return,
        };
        events.send(last_event(result)).ok();
    }
}

fn last_event(result: Result<Vec<Message>>) -> Event {
    match result {
        Ok(messages) => event("result", &json!({"messages": messages})),
        Err(e) => {
            crate::log::error("answer_failed", json!({"error_code": e.code, "detail": e.detail}));
            event("error", &e)
        }
    }
}

/// Runs in the background with the request's id and account in its logs.
fn spawn_logged(work: impl std::future::Future<Output = ()> + Send + 'static) {
    let (request_id, account) = (crate::log::request_id(), crate::log::account());
    tokio::spawn(
        crate::log::REQUEST_ID.scope(request_id, crate::log::ACCOUNT.scope(std::cell::Cell::new(account), work)),
    );
}

async fn ask(
    State(app): State<Arc<Api>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
    Body(body): Body<Ask>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let question = body.question.trim().to_owned();
    check_question(&question, app.limits.max_question_chars)?;
    let ready = prepare(&app, &token, id).await?;
    let model = Model::of(&app, &token);
    // Also refuses now, with a proper status, when no model is chosen.
    let context = model.context_size().await?;
    let keepalive = Duration::from_secs(app.limits.stream_keepalive_seconds);
    let (events, receiver) = tokio::sync::mpsc::unbounded_channel::<Event>();
    spawn_logged(Turn { app, token, conversation: id, ready, question, model, context }.finish(events));
    let stream = futures::stream::unfold(receiver, |mut r| async move { r.recv().await.map(|e| (Ok(e), r)) });
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(keepalive)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn history_is_the_last_few_messages() {
        assert_eq!(super::history_start(10, 6), 4);
    }
}
