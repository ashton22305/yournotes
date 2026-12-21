//! api: conversations and answers. A question, its answer and its citations are saved together,
//! or nothing is.

use crate::answering::{Answers, Asking};
use crate::api::{Api, Parts};
use crate::content::find_notebook;
use crate::store::{Store, Transaction};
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
use yn_answers::answer::{Question, Stage};
use yn_answers::grounding::{Claim, Doc, Kind, Outcome, Place, Refusal, Unread, VerifiedAnswer};
use yn_core::error::{Error, Result};
use yn_core::location::Location;
use yn_core::model_client::{Model, ModelGateway, ModelInfo};
use yn_core::web::{Body, Session, clean_line};

pub fn routes<P: Parts>() -> Router<Arc<Api<P>>> {
    Router::new()
        .route("/api/notebooks/{id}/conversations", get(list::<P>).post(add::<P>))
        .route("/api/conversations/{id}", get(one::<P>).patch(rename::<P>).delete(remove::<P>))
        .route("/api/conversations/{id}/messages", get(messages::<P>).post(ask::<P>))
}

#[derive(Serialize, sqlx::FromRow)]
pub struct Conversation {
    pub id: Uuid,
    pub notebook: Uuid,
    pub title: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created: time::OffsetDateTime,
}

async fn read(tx: &mut impl Transaction, id: Uuid) -> Result<Conversation> {
    tx.conversation(id).await?.ok_or_else(Error::not_found)
}

async fn list<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(notebook): Path<Uuid>,
) -> Result<Json<Vec<Conversation>>> {
    let mut tx = app.session(&token).await?;
    find_notebook(&mut tx, notebook).await?;
    Ok(Json(tx.conversations(notebook).await?))
}

async fn add<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(notebook): Path<Uuid>,
) -> Result<(StatusCode, Json<Conversation>)> {
    let mut tx = app.store.begin(&token).await?;
    let me = app.signed_in(&mut tx).await?;
    find_notebook(&mut tx, notebook).await?;
    let id = tx.add_conversation(me, notebook).await?;
    let made = read(&mut tx, id).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(made)))
}

async fn one<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
) -> Result<Json<Conversation>> {
    let mut tx = app.session(&token).await?;
    Ok(Json(read(&mut tx, id).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Titled {
    title: String,
}

async fn rename<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
    Body(body): Body<Titled>,
) -> Result<Json<Conversation>> {
    let title = clean_line(&body.title, app.limits.name_chars)?;
    let mut tx = app.session(&token).await?;
    tx.rename_conversation(id, &title).await?;
    let renamed = read(&mut tx, id).await?;
    tx.commit().await?;
    Ok(Json(renamed))
}

async fn remove<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
) -> Result<StatusCode> {
    let mut tx = app.session(&token).await?;
    if tx.delete_conversation(id).await? == 0 {
        return Err(Error::not_found());
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// What `message.body` holds. Citations are rows of their own.
#[derive(Serialize, Deserialize, Default)]
pub struct Stored {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(default)]
    claims: Vec<StoredClaim>,
    #[serde(default)]
    refusal: Option<Refusal>,
    #[serde(default)]
    incomplete: bool,
    /// Pictures the model was not shown.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unread: Vec<Unread>,
}

#[derive(Serialize, Deserialize)]
pub struct StoredClaim {
    id: String,
    text: String,
    kind: Kind,
    steps: Vec<String>,
    citations: Vec<usize>,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct Citation {
    #[serde(skip)]
    pub message_id: Uuid,
    pub number: i32,
    pub file: Option<Uuid>,
    pub note: Option<Uuid>,
    pub version: Option<Uuid>,
    pub title: String,
    pub location: sqlx::types::Json<Location>,
    pub picture: Option<Uuid>,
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
    unread: Vec<Unread>,
    #[serde(with = "time::serde::rfc3339")]
    created: time::OffsetDateTime,
}

pub type MessageRow = (Uuid, String, Option<String>, sqlx::types::Json<Stored>, time::OffsetDateTime);

pub(super) fn shown(c: &Citation) -> serde_json::Value {
    let note = c.note.zip(c.version).map(|(id, version)| json!({"id": id, "version": version}));
    let (number, file, title, location) = (c.number, c.file, &c.title, &c.location.0);
    json!({"number": number, "file": file, "note": note, "title": title, "location": location, "picture": c.picture})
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
        unread: body.unread,
        created,
    }
}

async fn read_messages(tx: &mut impl Transaction, conversation: Uuid, from_seq: i32) -> Result<Vec<Message>> {
    let rows = tx.messages(conversation, from_seq).await?;
    let citations = tx.citations(conversation, from_seq).await?;
    Ok(rows.into_iter().map(|row| to_message(row, &citations)).collect())
}

async fn messages<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<Message>>> {
    let mut tx = app.session(&token).await?;
    read(&mut tx, id).await?;
    Ok(Json(read_messages(&mut tx, id, 0).await?))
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

/// An earlier message as the model is shown it, cut short.
fn history_line(m: Message, chars: usize) -> Option<String> {
    let text = m.text.unwrap_or_else(|| m.claims.iter().map(|c| c.text.as_str()).collect::<Vec<_>>().join(" "));
    (!text.is_empty()).then(|| format!("{}: {}", m.role, text.chars().take(chars).collect::<String>()))
}

/// Everything that can refuse a question before any work is done. Only ready files and notes are
/// searched; the others are left out without a word.
async fn prepare<P: Parts>(app: &Api<P>, token: &str, conversation: Uuid) -> Result<Ready> {
    let mut tx = app.session(token).await?;
    let notebook = read(&mut tx, conversation).await?.notebook;
    if !tx.any_ready(notebook).await? {
        return Err(Error::conflict("Add a file or a note, or wait for one to be ready, before asking."));
    }
    let next = tx.next_seq(conversation).await?;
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
#[derive(Clone, Copy, Debug)]
pub struct Slot {
    pub account: Uuid,
    pub notebook: Uuid,
    pub conversation: Uuid,
    pub seq: i32,
}

/// A message to be saved.
pub struct NewMessage {
    pub role: &'static str,
    pub outcome: Option<&'static str>,
    pub body: Stored,
}

/// A citation to be saved: of a file, or of a version of a note.
#[derive(Debug)]
pub struct NewCitation {
    /// Counted from 1.
    pub number: i32,
    pub file: Option<Uuid>,
    pub version: Option<Uuid>,
    pub location: Location,
    pub picture: Option<Uuid>,
}

fn title_of(question: &str, chars: usize) -> String {
    question.lines().next().unwrap_or(question).chars().take(chars).collect()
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
    let (refusal, incomplete, unread) = (answer.refusal(), answer.incomplete(), answer.unread().to_vec());
    Stored { text: None, claims, refusal, incomplete, unread }
}

fn outcome_name(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Answered => "answered",
        Outcome::Partial => "partial",
        Outcome::NotInMaterial => "not_in_material",
    }
}

fn new_citation(number: i32, place: &Place) -> NewCitation {
    let (file, version) = match place.doc {
        Doc::File(id) => (Some(id), None),
        Doc::Note(id) => (None, Some(id)),
    };
    NewCitation { number, file, version, location: place.location.clone(), picture: place.picture }
}

/// The database checks each file is still ready and in this notebook, and takes its title.
async fn insert_citations(tx: &mut impl Transaction, at: Slot, message: Uuid, places: &[Place]) -> Result<()> {
    for (number, place) in (1..).zip(places) {
        tx.insert_citation(at, message, new_citation(number, place)).await?;
    }
    Ok(())
}

/// The question, then the answer with its citations.
async fn insert_exchange(tx: &mut impl Transaction, question: Slot, text: &str, answer: &VerifiedAnswer) -> Result<()> {
    let body = Stored { text: Some(text.to_owned()), ..Stored::default() };
    tx.insert_message(question, NewMessage { role: "user", outcome: None, body }).await?;
    let reply = Slot { seq: question.seq + 1, ..question };
    let outcome = Some(outcome_name(answer.outcome()));
    let message = NewMessage { role: "assistant", outcome, body: stored_answer(answer) };
    let message = tx.insert_message(reply, message).await?;
    insert_citations(tx, reply, message, answer.citations()).await
}

/// Saves both messages and the citations in one transaction, or nothing.
async fn save<P: Parts>(
    app: &Api<P>,
    token: &str,
    asked: &Exchange<'_>,
    answer: &VerifiedAnswer,
) -> Result<Vec<Message>> {
    let mut tx = app.store.begin(token).await?;
    let account = app.signed_in(&mut tx).await?;
    // Taking the numbers locks the conversation, so exchanges never interleave.
    let title = title_of(asked.question, app.limits.title_chars);
    let seq = tx.take_numbers(asked.conversation, &title).await?.ok_or_else(Error::not_found)?;
    let question = Slot { account, notebook: asked.notebook, conversation: asked.conversation, seq };
    insert_exchange(&mut tx, question, asked.question, answer).await?;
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
struct Turn<P: Parts> {
    app: Arc<Api<P>>,
    token: String,
    conversation: Uuid,
    ready: Ready,
    question: String,
    model: <P::Gateway as ModelGateway>::Model,
    info: ModelInfo,
}

impl<P: Parts> Turn<P> {
    async fn run(&self, events: &tokio::sync::mpsc::UnboundedSender<Event>) -> Result<Vec<Message>> {
        let progress = |stage: Stage, count: Option<usize>| {
            events.send(event("progress", &json!({"stage": stage, "count": count}))).ok();
        };
        let (notebook, history) = (self.ready.notebook, self.ready.history.clone());
        let question = Question { session: &self.token, notebook, text: &self.question, history };
        let asking = Asking { limits: &self.app.limits, info: &self.info, question };
        let found = self.app.answers.answer(asking, &self.model, progress).await?;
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
            yn_core::log::error("answer_failed", json!({"error_code": e.code, "detail": e.detail}));
            event("error", &e)
        }
    }
}

/// Runs in the background with the request's id and account in its logs.
fn spawn_logged(work: impl std::future::Future<Output = ()> + Send + 'static) {
    tokio::spawn(yn_core::log::scoped(work));
}

async fn ask<P: Parts>(
    State(app): State<Arc<Api<P>>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
    Body(body): Body<Ask>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let question = body.question.trim().to_owned();
    check_question(&question, app.limits.max_question_chars)?;
    let ready = prepare(&app, &token, id).await?;
    let model = app.gateway.for_session(&token);
    // Also refuses now, with a proper status, when no model is chosen.
    let info = model.info().await?;
    let keepalive = Duration::from_secs(app.limits.stream_keepalive_seconds);
    let (events, receiver) = tokio::sync::mpsc::unbounded_channel::<Event>();
    spawn_logged(Turn { app, token, conversation: id, ready, question, model, info }.finish(events));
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
