//! api: conversations and answers. A question, its answer and its citations are saved together,
//! or nothing is.

use super::api::Api;
use super::content::find_notebook;
use crate::answer::{self, Question, Search, Stage, Tuning};
use crate::db::{self, Tx};
use crate::error::{Dependency, Error, Result};
use crate::grounding::{Kind, Outcome, Refusal, VerifiedAnswer};
use crate::llm::{Chat, ChatReply, ChatRequest};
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
    title: String,
    page: i32,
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

async fn read_messages(tx: &mut Tx, conversation: Uuid, from_seq: i32) -> Result<Vec<Message>> {
    let rows: Vec<MessageRow> = sqlx::query_as(
        "SELECT id, role, outcome, body, created_at FROM message WHERE conversation_id = $1 AND seq >= $2 ORDER BY seq",
    )
    .bind(conversation)
    .bind(from_seq)
    .fetch_all(&mut **tx)
    .await?;
    let citations: Vec<Citation> = sqlx::query_as(
        "SELECT c.message_id, c.number, c.source_id AS file, c.source_title AS title, c.page
         FROM citation c JOIN message m ON m.id = c.message_id
         WHERE m.conversation_id = $1 AND m.seq >= $2 ORDER BY c.number",
    )
    .bind(conversation)
    .bind(from_seq)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, role, outcome, sqlx::types::Json(body), created)| Message {
            id,
            role,
            text: body.text,
            outcome,
            refusal: body.refusal,
            claims: body.claims,
            citations: citations
                .iter()
                .filter(|c| c.message_id == id)
                .map(|c| json!({"number": c.number, "file": c.file, "title": c.title, "location": {"page": c.page}}))
                .collect(),
            incomplete: body.incomplete,
            created,
        })
        .collect())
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

/// Everything that can refuse a question before any work is done.
async fn prepare(app: &Api, token: &str, conversation: Uuid) -> Result<Ready> {
    let mut tx = db::as_session(&app.db, token).await?;
    app.signed_in(&mut tx).await?;
    let notebook = read(&mut tx, conversation).await?.notebook;
    // Only ready files are searched; the others are left out without a word.
    let (any_ready,): (bool,) =
        sqlx::query_as("SELECT EXISTS (SELECT 1 FROM source WHERE notebook_id = $1 AND status = 'ready')")
            .bind(notebook)
            .fetch_one(&mut *tx)
            .await?;
    if !any_ready {
        return Err(Error::conflict("Add a file, or wait for one to be ready, before asking."));
    }
    let (next,): (i32,) = sqlx::query_as("SELECT next_seq FROM conversation WHERE id = $1")
        .bind(conversation)
        .fetch_one(&mut *tx)
        .await?;
    let recent = read_messages(&mut tx, conversation, history_start(next, app.limits.history_messages)).await?;
    let history = recent
        .into_iter()
        .filter_map(|m| {
            let text = m.text.unwrap_or_else(|| m.claims.iter().map(|c| c.text.as_str()).collect::<Vec<_>>().join(" "));
            (!text.is_empty())
                .then(|| format!("{}: {}", m.role, text.chars().take(app.limits.history_chars).collect::<String>()))
        })
        .collect();
    Ok(Ready { notebook, history })
}

/// Saves both messages and the citations in one transaction, or nothing.
async fn save(
    app: &Api,
    token: &str,
    conversation: Uuid,
    notebook: Uuid,
    question: &str,
    answer: &VerifiedAnswer,
) -> Result<Vec<Message>> {
    let mut tx = db::as_session(&app.db, token).await?;
    let me = app.signed_in(&mut tx).await?;
    // Taking the numbers locks the conversation, so exchanges never interleave.
    let row: Option<(i32,)> = sqlx::query_as(
        "UPDATE conversation SET next_seq = next_seq + 2, title = coalesce(title, $2) WHERE id = $1 RETURNING next_seq - 2",
    )
    .bind(conversation)
    .bind(question.lines().next().unwrap_or(question).chars().take(app.limits.title_chars).collect::<String>())
    .fetch_optional(&mut *tx)
    .await?;
    let (seq,) = row.ok_or_else(Error::not_found)?;

    let insert = "INSERT INTO message (account_id, notebook_id, conversation_id, seq, role, outcome, body)
                  VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id";
    let asked = Stored { text: Some(question.to_owned()), ..Stored::default() };
    sqlx::query(insert)
        .bind(me)
        .bind(notebook)
        .bind(conversation)
        .bind(seq)
        .bind("user")
        .bind(None::<&str>)
        .bind(sqlx::types::Json(asked))
        .execute(&mut *tx)
        .await?;
    let body = Stored {
        text: None,
        claims: answer
            .claims()
            .iter()
            .map(|c| StoredClaim {
                id: c.id.clone(),
                text: c.text.clone(),
                kind: c.kind,
                steps: c.steps.clone(),
                citations: c.citations.clone(),
            })
            .collect(),
        refusal: answer.refusal(),
        incomplete: answer.incomplete(),
    };
    let outcome = match answer.outcome() {
        Outcome::Answered => "answered",
        Outcome::Partial => "partial",
        Outcome::NotInMaterial => "not_in_material",
    };
    let (message,): (Uuid,) = sqlx::query_as(insert)
        .bind(me)
        .bind(notebook)
        .bind(conversation)
        .bind(seq + 1)
        .bind("assistant")
        .bind(outcome)
        .bind(sqlx::types::Json(body))
        .fetch_one(&mut *tx)
        .await?;
    // The database checks each file is still ready and in this notebook, and takes its title.
    for (n, place) in answer.citations().iter().enumerate() {
        sqlx::query(
            "INSERT INTO citation (account_id, notebook_id, message_id, number, source_id, source_title, page)
             VALUES ($1, $2, $3, $4, $5, '', $6)",
        )
        .bind(me)
        .bind(notebook)
        .bind(message)
        .bind(n as i32 + 1)
        .bind(place.source_id)
        .bind(place.page)
        .execute(&mut *tx)
        .await?;
    }
    let saved = read_messages(&mut tx, conversation, seq).await?;
    tx.commit().await?;
    Ok(saved)
}

#[expect(clippy::expect_used, reason = "the shapes sent are our own structs and always serialize")]
fn event(name: &str, data: &impl Serialize) -> Event {
    Event::default().event(name).json_data(data).expect("our own shapes serialize")
}

async fn ask(
    State(app): State<Arc<Api>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
    Body(body): Body<Ask>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let question = body.question.trim().to_owned();
    let max = app.max_question_chars;
    let app_keepalive = app.limits.stream_keepalive_seconds;
    if question.is_empty() || question.chars().count() > max || question.contains('\0') {
        return Err(Error::invalid(format!("Ask a question of 1 to {max} characters.")));
    }
    let ready = prepare(&app, &token, id).await?;
    let model = Model {
        http: app.http.clone(),
        url: app.gateway_url.clone(),
        session: token.clone(),
        request_id: crate::log::request_id(),
    };
    // Also refuses now, with a proper status, when no model is chosen.
    let context = model.context_size().await?;

    let (events, receiver) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let request_id = crate::log::request_id();
    let work = async move {
        let progress = |stage: Stage, count: Option<usize>| {
            events.send(event("progress", &json!({"stage": stage, "count": count}))).ok();
        };
        let search = Search {
            db: &app.db,
            embedder: &app.embedder,
            query_prefix: &app.query_prefix,
            embed_timeout: app.embed_timeout,
            min_similarity: app.min_similarity,
            tuning: Tuning {
                candidates: app.limits.search_candidates,
                keep: app.limits.search_keep,
                rrf_k: app.limits.rrf_k,
                keyword_terms: app.limits.keyword_terms,
                framing_tokens: app.limits.framing_tokens,
                min_passage_tokens: app.limits.min_passage_tokens,
            },
            grounding: crate::grounding::Rules {
                max_claims: app.limits.max_claims,
                max_citations: app.limits.max_citations,
                max_claim_chars: app.limits.max_claim_chars,
                draft_max_tokens: app.limits.draft_max_tokens,
                verify_max_tokens: app.limits.verify_max_tokens,
                quote_short_chars: app.limits.quote_short_chars,
                quote_word_letters: app.limits.quote_word_letters,
                quote_max_chars: app.limits.quote_max_chars,
                quote_min_alphanumeric: app.limits.quote_min_alphanumeric,
            },
        };
        let run = async {
            let asked = Question { session: &token, notebook: ready.notebook, text: &question, history: ready.history };
            let found = answer::answer(&search, &model, context, asked, progress).await?;
            save(&app, &token, id, ready.notebook, &question, &found).await
        };
        // Under the limit after which Azure closes the request. Past it, nothing is saved.
        let result = tokio::select! {
            r = tokio::time::timeout(app.answer_timeout, run) => r.unwrap_or_else(|_| {
                Err(Error::too_slow())
            }),
            // The browser went away: stop, saving nothing.
            () = events.closed() => return,
        };
        let last = match result {
            Ok(messages) => event("result", &json!({"messages": messages})),
            Err(e) => {
                crate::log::error("answer_failed", json!({"error_code": e.code, "detail": e.detail}));
                event("error", &e)
            }
        };
        events.send(last).ok();
    };
    let account = crate::log::account();
    tokio::spawn(
        crate::log::REQUEST_ID.scope(request_id, crate::log::ACCOUNT.scope(std::cell::Cell::new(account), work)),
    );
    let stream = futures::stream::unfold(receiver, |mut r| async move { r.recv().await.map(|e| (Ok(e), r)) });
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(app_keepalive))))
}

#[cfg(test)]
mod tests {
    #[test]
    fn history_is_the_last_few_messages() {
        assert_eq!(super::history_start(10, 6), 4);
    }
}
