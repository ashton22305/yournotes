//! Your models, and every call to them. The only service that reads model keys or connects to a
//! model. Two listeners: `management` behind the proxy, `internal` for the api only.

use crate::lanes::{Lane, Slot};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;
use yn_core::caller::Caller;
use yn_core::db::{self, Tx};
use yn_core::error::{Code, Dependency, Error, Result};
use yn_core::llm::{ChatMessage, ChatReply, ChatRequest, Image, estimate_tokens};
use yn_core::llm::{GAVE_WAY, REFUSED, REPLY_TOO_LARGE, TIMED_OUT, UNREADABLE_REPLY};
use yn_core::model_client::ModelInfo;
use yn_core::netguard::{self, Range};
use yn_core::vault::Vault;
use yn_core::vault::model_key_binding;
use yn_core::web::{Body, Session, clean_line};

const RATE_LIMITED: &str = "The model is rate limited. Try again.";

pub struct Gateway {
    pub db: PgPool,
    pub vault: Vault,
    pub blocked: Vec<Range>,
    pub limits: yn_core::config::Limits,
    /// Calls in progress per model (one gateway replica).
    queues: Mutex<HashMap<Uuid, Arc<Lane>>>,
}

impl Gateway {
    pub fn new(db: PgPool, vault: Vault, limits: &yn_core::config::Limits) -> Result<Self> {
        // An unreadable range would leave the address guard open, so the service does not start.
        let parse = |r: &String| Range::parse(r).ok_or_else(|| Error::internal(format!("bad blocked range {r}")));
        Ok(Self {
            db,
            vault,
            blocked: limits.blocked_ranges.iter().map(parse).collect::<Result<_>>()?,
            limits: limits.clone(),
            queues: Mutex::default(),
        })
    }

    /// A person waits for an answer; a job can give a model longer. Pictures take a model longer
    /// than text.
    fn call_timeout(&self, caller: &Caller, request: &ChatRequest) -> Duration {
        let pictures = request.messages.iter().any(|m| !m.images.is_empty());
        let seconds = match caller {
            Caller::Lease(_) => self.limits.job_model_call_seconds,
            Caller::Session(_) if pictures => self.limits.picture_call_seconds,
            Caller::Session(_) => self.limits.model_call_seconds,
        };
        Duration::from_secs(seconds)
    }
}

pub fn management(state: Arc<Gateway>) -> Router {
    Router::new()
        .route("/api/endpoints", get(list).post(add))
        .route("/api/endpoints/choice", put(choose))
        .route("/api/endpoints/shared", put(set_shared))
        .route("/api/endpoints/{id}", patch(change).delete(remove))
        .with_state(state)
}

pub fn internal(state: Arc<Gateway>) -> Router {
    Router::new().route("/internal/model", get(model_info)).route("/internal/chat", post(chat)).with_state(state)
}

#[derive(sqlx::FromRow, Clone)]
struct Endpoint {
    id: Uuid,
    account_id: Option<Uuid>,
    name: String,
    base_url: String,
    model: String,
    context_tokens: i32,
    vision: bool,
    reasoning: bool,
    key_cipher: Option<Vec<u8>>,
    key_version: Option<i32>,
    revision: i32,
}

const COLUMNS: &str =
    "id, account_id, name, base_url, model, context_tokens, vision, reasoning, key_cipher, key_version, revision";

#[derive(Serialize)]
struct View {
    id: Uuid,
    name: String,
    base_url: String,
    model: String,
    context_size: i32,
    has_key: bool,
    capabilities: serde_json::Value,
    revision: i32,
}

impl From<Endpoint> for View {
    fn from(e: Endpoint) -> Self {
        Self {
            id: e.id,
            name: e.name,
            base_url: e.base_url,
            model: e.model,
            context_size: e.context_tokens,
            has_key: e.key_cipher.is_some(),
            capabilities: serde_json::json!({"vision": e.vision, "reasoning": e.reasoning}),
            revision: e.revision,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    name: String,
    base_url: String,
    model: String,
    context_size: i32,
    /// Whether the model reads images. Set by the person adding it.
    #[serde(default)]
    vision: bool,
    /// Whether it thinks before it answers (and so takes a different request form).
    #[serde(default)]
    reasoning: bool,
    /// Absent: keep the stored key. Empty: no key.
    key: Option<String>,
    revision: Option<i32>,
}

async fn account(tx: &mut Tx) -> Result<Uuid> {
    let (id,): (Option<Uuid>,) = sqlx::query_as("SELECT current_account()").fetch_one(&mut **tx).await?;
    let id = id.ok_or_else(Error::unauthenticated)?;
    yn_core::log::set_account(id);
    Ok(id)
}

async fn all_endpoints(tx: &mut Tx) -> Result<Vec<Endpoint>> {
    let sql = sqlx::AssertSqlSafe(format!("SELECT {COLUMNS} FROM endpoint ORDER BY created_at"));
    Ok(sqlx::query_as(sql).fetch_all(&mut **tx).await?)
}

/// `shared` for the shared model, otherwise the own model chosen, if any.
async fn choice_of(tx: &mut Tx, me: Uuid) -> Result<(String, Option<Uuid>)> {
    let choice = "SELECT model_choice, chosen_endpoint FROM account WHERE id = $1";
    Ok(sqlx::query_as(choice).bind(me).fetch_one(&mut **tx).await?)
}

/// A person's own models, and the shared one as much as they may see of it.
fn split_endpoints(all: Vec<Endpoint>, admin: bool) -> Result<(Vec<View>, serde_json::Value)> {
    let (mut own, mut shared) = (vec![], serde_json::Value::Null);
    for endpoint in all {
        if endpoint.account_id.is_some() {
            own.push(View::from(endpoint));
        } else if admin {
            shared = serde_json::to_value(View::from(endpoint)).map_err(Error::internal)?;
        } else {
            // Users see that there is one, not where it is.
            shared = serde_json::json!({"name": endpoint.name, "model": endpoint.model});
        }
    }
    Ok((own, shared))
}

async fn list(State(app): State<Arc<Gateway>>, Session(token): Session) -> Result<Json<serde_json::Value>> {
    let mut tx = db::as_session(&app.db, &token).await?;
    let me = account(&mut tx).await?;
    let all = all_endpoints(&mut tx).await?;
    let (choice, chosen) = choice_of(&mut tx, me).await?;
    let (admin,): (bool,) = sqlx::query_as("SELECT is_recent_admin()").fetch_one(&mut *tx).await?;
    let (own, shared) = split_endpoints(all, admin)?;
    let choice = if choice == "shared" { Some("shared".to_owned()) } else { chosen.map(|id| id.to_string()) };
    Ok(Json(serde_json::json!({"models": own, "shared": shared, "choice": choice})))
}

async fn granted(tx: &mut Tx, owner: Option<Uuid>, url: &url::Url) -> Result<bool> {
    let (found,): (bool,) = sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM private_grant
         WHERE account_id IS NOT DISTINCT FROM $1 AND host = $2 AND port = $3)",
    )
    .bind(owner)
    .bind(netguard::host_of(url))
    .bind(i32::from(url.port_or_known_default().unwrap_or(443)))
    .fetch_one(&mut **tx)
    .await?;
    Ok(found)
}

/// A call that gave no reply. `billed` when the model may well have done the work anyway.
struct Failed {
    error: Error,
    billed: bool,
}

fn down() -> Error {
    Error::unavailable(Dependency::ChatModel)
}

/// The call was sent and no whole answer came in time: the model may still have done the work.
fn timed_out() -> Error {
    let mut error = down();
    error.message = TIMED_OUT.into();
    error
}

/// A job's turn at the model has not come: not an outage.
fn gave_way() -> Error {
    let mut error = down();
    error.message = GAVE_WAY.into();
    error
}

fn unusable(message: &str) -> Error {
    Error::upstream(Dependency::ChatModel, message)
}

fn unpaid(error: Error) -> Failed {
    Failed { error, billed: false }
}

fn paid(error: Error) -> Failed {
    Failed { error, billed: true }
}

/// A model that cannot answer now: rate limited is said as such, under the same code.
fn busy(status: u16) -> Error {
    let mut error = down();
    if status == StatusCode::TOO_MANY_REQUESTS.as_u16() {
        error.message = RATE_LIMITED.into();
    }
    error
}

/// What a status other than success means. Nothing for success.
fn refusal_for(status: u16) -> Option<Error> {
    match status {
        200 => None,
        401 | 403 => Some(unusable("The model rejected the key.")),
        404 => Some(unusable("No model was found at that URL with that name.")),
        429 | 500..=599 => Some(busy(status)),
        400 | 422 => Some(unusable(REFUSED)),
        s if s == StatusCode::PAYLOAD_TOO_LARGE.as_u16() => Some(unusable(REFUSED)),
        _ => Some(unusable("The model returned an unexpected response.")),
    }
}

async fn read_bounded(mut response: reqwest::Response, max_reply: usize) -> std::result::Result<Vec<u8>, Failed> {
    let mut bytes = Vec::new();
    while let Some(part) = response.chunk().await.map_err(|_| paid(timed_out()))? {
        bytes.extend_from_slice(&part);
        if bytes.len() > max_reply {
            return Err(paid(unusable(REPLY_TOO_LARGE)));
        }
    }
    Ok(bytes)
}

/// How long a call may take, how much reply is kept, and how long to wait before trying a rate
/// limited model again.
#[derive(Clone, Copy)]
struct Bounds {
    timeout: Duration,
    max_reply: usize,
    retry_wait: Duration,
}

/// One request to the model, with the response bounded. Error bodies are never read into logs.
async fn post_model(
    client: &reqwest::Client,
    base_url: &str,
    key: Option<&str>,
    body: &serde_json::Value,
    bounds: Bounds,
) -> std::result::Result<serde_json::Value, Failed> {
    let mut request = client.post(format!("{base_url}/chat/completions")).timeout(bounds.timeout).json(body);
    if let Some(key) = key {
        request = request.bearer_auth(key);
    }
    let sent = request.send().await;
    let response =
        sent.map_err(|e| if e.is_timeout() && !e.is_connect() { paid(timed_out()) } else { unpaid(down()) })?;
    if let Some(error) = refusal_for(response.status().as_u16()) {
        return Err(unpaid(error));
    }
    let bytes = read_bounded(response, bounds.max_reply).await?;
    let reply: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| paid(unusable(UNREADABLE_REPLY)))?;
    // Some providers report a bad key, model or balance inside a 200.
    if reply.get("error").is_some_and(|e| !e.is_null()) {
        return Err(unpaid(unusable("The model reported an error.")));
    }
    Ok(reply)
}

/// A rate limited call is made once more after a short wait. Both tries and the wait fit within the
/// call's one time limit, so the answer's limit is not stretched.
async fn post_retrying(
    client: &reqwest::Client,
    base_url: &str,
    key: Option<&str>,
    body: &serde_json::Value,
    bounds: Bounds,
) -> std::result::Result<serde_json::Value, Failed> {
    let started = Instant::now();
    let first = post_model(client, base_url, key, body, bounds).await;
    let left = bounds.timeout.saturating_sub(started.elapsed() + bounds.retry_wait);
    let limited = first.as_ref().is_err_and(|f| f.error.message == RATE_LIMITED);
    if !limited || left.is_zero() {
        return first;
    }
    tokio::time::sleep(bounds.retry_wait).await;
    post_model(client, base_url, key, body, Bounds { timeout: left, ..bounds }).await
}

fn content(reply: &serde_json::Value) -> Option<ChatReply> {
    let choice = reply.get("choices")?.get(0)?;
    Some(ChatReply {
        content: choice.get("message")?.get("content")?.as_str()?.to_owned(),
        truncated: choice.get("finish_reason").and_then(|r| r.as_str()) == Some("length"),
    })
}

/// How much reply to allow. A reasoning model thinks first, so it gets `headroom` more, but never
/// so much that prompt and reply together pass the model's context.
fn allowance(request: &ChatRequest, reasoning: bool, headroom: u32, context: usize, prompt: usize) -> u32 {
    if !reasoning {
        return request.max_tokens;
    }
    let free = u32::try_from(context.saturating_sub(prompt)).unwrap_or(u32::MAX);
    (request.max_tokens + headroom).min(free).max(request.max_tokens)
}

fn prompt_tokens(request: &ChatRequest, per_picture: usize) -> usize {
    request.messages.iter().map(|m| estimate_tokens(&m.content) + m.images.len() * per_picture).sum()
}

/// A message as OpenAI-compatible models take it: text alone, or text and then each picture after
/// its label.
fn message_body(message: &ChatMessage) -> serde_json::Value {
    if message.images.is_empty() {
        return serde_json::json!({"role": message.role, "content": message.content});
    }
    let text = |text: &str| serde_json::json!({"type": "text", "text": text});
    let picture = |i: &Image| {
        let url = format!("data:{};base64,{}", i.media_type, i.data);
        serde_json::json!({"type": "image_url", "image_url": {"url": url}})
    };
    let mut parts = vec![text(&message.content)];
    parts.extend(message.images.iter().flat_map(|i| [text(&i.label), picture(i)]));
    serde_json::json!({"role": message.role, "content": parts})
}

/// The one request format: OpenAI-compatible chat completions. Every model is assumed to take a
/// JSON schema. A reasoning model takes the newer name for the reply cap and no temperature.
fn request_body(model: &str, request: &ChatRequest, reasoning: bool, cap: u32) -> serde_json::Value {
    let messages: Vec<_> = request.messages.iter().map(message_body).collect();
    let mut body = serde_json::json!({"model": model, "messages": messages});
    if reasoning {
        body["max_completion_tokens"] = cap.into();
    } else {
        body["max_tokens"] = cap.into();
        body["temperature"] = serde_json::json!(request.temperature);
    }
    if let Some(schema) = &request.schema {
        body["response_format"] = serde_json::json!({"type": "json_schema", "json_schema": {"name": "reply", "strict": true, "schema": schema}});
    }
    body
}

/// Who to call, and how it is called.
struct Target<'a> {
    client: &'a reqwest::Client,
    base_url: &'a str,
    key: Option<&'a str>,
    model: &'a str,
    context: usize,
    reasoning: bool,
    picture_tokens: usize,
}

/// Sends the request, again if rate limited. Also gives the tokens spent.
async fn complete(
    to: &Target<'_>,
    request: &ChatRequest,
    headroom: u32,
    bounds: Bounds,
) -> (Result<serde_json::Value>, u64) {
    let prompt = prompt_tokens(request, to.picture_tokens);
    let cap = allowance(request, to.reasoning, headroom, to.context, prompt);
    let body = request_body(to.model, request, to.reasoning, cap);
    match post_retrying(to.client, to.base_url, to.key, &body, bounds).await {
        Ok(reply) => {
            let out = content(&reply);
            let estimate = prompt + out.as_ref().map_or(0, |o| estimate_tokens(&o.content));
            let spent = reply["usage"]["total_tokens"].as_u64().unwrap_or(estimate as u64);
            (Ok(reply), spent)
        }
        Err(failed) => {
            let spent = if failed.billed { prompt as u64 + u64::from(cap) } else { 0 };
            (Err(failed.error), spent)
        }
    }
}

/// A test call with synthetic input: is there a chat model there, and does the key work?
async fn probe(to: &Target<'_>, limits: &yn_core::config::Limits) -> Result<()> {
    let request = ChatRequest {
        messages: vec![ChatMessage::new("user", "Reply with OK.")],
        max_tokens: limits.model_probe_tokens,
        temperature: 0.0,
        schema: None,
    };
    let bounds = Bounds {
        timeout: Duration::from_secs(limits.model_probe_seconds),
        max_reply: limits.model_reply_max_bytes(),
        retry_wait: Duration::from_secs(limits.model_retry_seconds),
    };
    // No headroom: a reasoning model may spend all of this thinking, and an empty reply cut short is
    // still proof that the address, the key and the model name work.
    let reply = complete(to, &request, 0, bounds).await.0?;
    reply
        .get("choices")
        .and_then(serde_json::Value::as_array)
        .filter(|choices| !choices.is_empty())
        .map(|_| ())
        .ok_or_else(|| Error::upstream(Dependency::ChatModel, "That isn't an OpenAI-compatible chat model."))
}

/// A model as it is about to be saved, once everything about it has been checked.
struct Candidate {
    owner: Option<Uuid>,
    id: Uuid,
    name: String,
    model: String,
    base_url: String,
    url: url::Url,
    key: Option<String>,
}

fn check_context(limits: &yn_core::config::Limits, size: i32) -> Result<()> {
    if !(limits.min_model_context..=limits.max_model_context).contains(&size) {
        return Err(Error::invalid(format!(
            "The context size must be between {} and {} tokens.",
            limits.min_model_context, limits.max_model_context
        )));
    }
    Ok(())
}

/// The stored key, when the person did not send a new one and the URL is the same.
fn kept_key(app: &Gateway, old: Option<&Endpoint>, new: &Settings, base_url: &str) -> Result<Option<String>> {
    let Some(o) = old.filter(|o| new.key.is_none() && o.key_cipher.is_some()) else {
        return Ok(None);
    };
    if o.base_url != base_url {
        return Err(Error::invalid("Enter the key again, because the URL changed."));
    }
    let cipher = o.key_cipher.as_deref().unwrap_or_default();
    let bound = model_key_binding(o.account_id, o.id, &o.base_url);
    Ok(Some(app.vault.decrypt(cipher, o.key_version.unwrap_or_default(), &bound)?))
}

fn candidate(app: &Gateway, owner: Option<Uuid>, old: Option<&Endpoint>, new: &Settings) -> Result<Candidate> {
    let limits = &app.limits;
    let name = clean_line(&new.name, limits.model_name_chars)?;
    let model = clean_line(&new.model, limits.model_id_chars)?;
    check_context(limits, new.context_size)?;
    let (base_url, url) = netguard::normalize(&new.base_url)?;
    let id = old.map_or_else(Uuid::new_v4, |o| o.id);
    let kept = kept_key(app, old, new, &base_url)?;
    let key = new.key.clone().filter(|k| !k.is_empty()).or(kept);
    Ok(Candidate { owner, id, name, model, base_url, url, key })
}

/// Calls the model once with synthetic input.
async fn try_out(app: &Gateway, token: &str, c: &Candidate, new: &Settings) -> Result<()> {
    let mut tx = db::as_session(&app.db, token).await?;
    let allowed = granted(&mut tx, c.owner, &c.url).await?;
    drop(tx); // No transaction is held open while calling out.
    let client = netguard::client(&c.url, allowed, &app.blocked).await?;
    let context = usize::try_from(new.context_size).unwrap_or_default();
    let (base_url, model) = (&c.base_url, &c.model);
    let (key, reasoning, picture_tokens) = (c.key.as_deref(), new.reasoning, app.limits.picture_tokens);
    let target = Target { client: &client, base_url, key, model, context, reasoning, picture_tokens };
    probe(&target, &app.limits).await
}

const UPDATE_ENDPOINT: &str =
    "UPDATE endpoint SET name = $3, base_url = $4, model = $5, context_tokens = $6, vision = $7,
    reasoning = $11, key_cipher = $8, key_version = $9, revision = revision + 1
    WHERE id = $1 AND account_id IS NOT DISTINCT FROM $2 AND revision = $10";
const INSERT_ENDPOINT: &str = "INSERT INTO endpoint (id, account_id, name, base_url, model, context_tokens, vision,
    reasoning, key_cipher, key_version) SELECT $1, $2, $3, $4, $5, $6, $7, $11, $8, $9 WHERE $10 IS NOT NULL";

async fn endpoint_by_id(tx: &mut Tx, id: Uuid) -> Result<Endpoint> {
    let sql = sqlx::AssertSqlSafe(format!("SELECT {COLUMNS} FROM endpoint WHERE id = $1"));
    Ok(sqlx::query_as(sql).bind(id).fetch_one(&mut **tx).await?)
}

/// Encrypts the key and writes the row, if it is still the revision the person saw.
async fn write(app: &Gateway, token: &str, c: &Candidate, old: Option<&Endpoint>, new: &Settings) -> Result<Endpoint> {
    let sealed =
        c.key.as_deref().map(|k| app.vault.encrypt(k, &model_key_binding(c.owner, c.id, &c.base_url))).transpose()?;
    let (cipher, version) = sealed.unzip();
    let mut tx = db::as_session(&app.db, token).await?;
    let revision = old.map_or(0, |o| new.revision.unwrap_or(o.revision));
    let query = sqlx::query(if old.is_some() { UPDATE_ENDPOINT } else { INSERT_ENDPOINT });
    let query = query.bind(c.id).bind(c.owner).bind(&c.name).bind(&c.base_url).bind(&c.model);
    let done = query.bind(new.context_size).bind(new.vision).bind(cipher).bind(version).bind(revision);
    if done.bind(new.reasoning).execute(&mut *tx).await?.rows_affected() != 1 {
        return Err(Error::conflict("That model was changed elsewhere. Reload and try again."));
    }
    let saved = endpoint_by_id(&mut tx, c.id).await?;
    tx.commit().await?;
    Ok(saved)
}

/// Checks the URL, tries the model, encrypts the key and saves. `old` is the row being changed.
async fn save(app: &Gateway, token: &str, owner: Option<Uuid>, old: Option<Endpoint>, new: Settings) -> Result<View> {
    let c = candidate(app, owner, old.as_ref(), &new)?;
    try_out(app, token, &c, &new).await?;
    Ok(write(app, token, &c, old.as_ref(), &new).await?.into())
}

async fn add(
    State(app): State<Arc<Gateway>>,
    Session(token): Session,
    Body(new): Body<Settings>,
) -> Result<(StatusCode, Json<View>)> {
    let mut tx = db::as_session(&app.db, &token).await?;
    let me = account(&mut tx).await?;
    let (count,): (i64,) =
        sqlx::query_as("SELECT count(*) FROM endpoint WHERE account_id = $1").bind(me).fetch_one(&mut *tx).await?;
    drop(tx);
    if count >= app.limits.models_per_user {
        return Err(Error::conflict("Delete a model before adding another."));
    }
    let view = save(&app, &token, Some(me), None, new).await?;
    Ok((StatusCode::CREATED, Json(view)))
}

async fn find(tx: &mut Tx, id: Uuid, owner: Uuid) -> Result<Endpoint> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT {COLUMNS} FROM endpoint WHERE id = $1 AND account_id = $2")))
        .bind(id)
        .bind(owner)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(Error::not_found)
}

async fn change(
    State(app): State<Arc<Gateway>>,
    Session(token): Session,
    Path(id): Path<Uuid>,
    Body(new): Body<Settings>,
) -> Result<Json<View>> {
    let mut tx = db::as_session(&app.db, &token).await?;
    let me = account(&mut tx).await?;
    let old = find(&mut tx, id, me).await?;
    drop(tx);
    Ok(Json(save(&app, &token, Some(me), Some(old), new).await?))
}

async fn set_shared(
    State(app): State<Arc<Gateway>>,
    Session(token): Session,
    Body(new): Body<Settings>,
) -> Result<Json<View>> {
    let mut tx = db::as_session(&app.db, &token).await?;
    let (admin,): (bool,) = sqlx::query_as("SELECT is_recent_admin()").fetch_one(&mut *tx).await?;
    if !admin {
        return Err(Error::forbidden("Only an admin, signed in within the last hour, can set the shared model."));
    }
    let old: Option<Endpoint> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT {COLUMNS} FROM endpoint WHERE account_id IS NULL")))
            .fetch_optional(&mut *tx)
            .await?;
    drop(tx);
    let view = save(&app, &token, None, old, new).await?;
    yn_core::log::info("shared_model_set", serde_json::json!({"target_id": view.id}));
    Ok(Json(view))
}

async fn remove(State(app): State<Arc<Gateway>>, Session(token): Session, Path(id): Path<Uuid>) -> Result<StatusCode> {
    let mut tx = db::as_session(&app.db, &token).await?;
    let me = account(&mut tx).await?;
    let done = sqlx::query("DELETE FROM endpoint WHERE id = $1 AND account_id = $2")
        .bind(id)
        .bind(me)
        .execute(&mut *tx)
        .await?;
    if done.rows_affected() != 1 {
        return Err(Error::not_found());
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    choice: String,
}

async fn choose(State(app): State<Arc<Gateway>>, Session(token): Session, Body(c): Body<Choice>) -> Result<StatusCode> {
    let mut tx = db::as_session(&app.db, &token).await?;
    let me = account(&mut tx).await?;
    let (kind, id) = match c.choice.as_str() {
        "shared" => ("shared", None),
        other => {
            let id: Uuid = other.parse().map_err(|_| Error::not_found())?;
            find(&mut tx, id, me).await?;
            ("own", Some(id))
        }
    };
    sqlx::query("UPDATE account SET model_choice = $2, chosen_endpoint = $3 WHERE id = $1")
        .bind(me)
        .bind(kind)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The model this account has chosen. Never quietly another one.
async fn chosen(tx: &mut Tx) -> Result<(Uuid, Endpoint)> {
    let me = account(tx).await?;
    let (choice, id) = choice_of(tx, me).await?;
    let sql = sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM endpoint WHERE CASE WHEN $1 = 'shared' THEN account_id IS NULL ELSE id = $2 END"
    ));
    let found: Option<Endpoint> = sqlx::query_as(sql).bind(&choice).bind(id).fetch_optional(&mut **tx).await?;
    let endpoint = found.ok_or_else(|| Error::conflict("Choose a model in Settings before asking."))?;
    Ok((me, endpoint))
}

const NO_PINNED_MODEL: &str = "No model was chosen, or it has been deleted. Choose one in Settings and try again.";

/// The model the leased job was queued with.
async fn pinned(tx: &mut Tx) -> Result<(Uuid, Endpoint)> {
    let me = account(tx).await?;
    let sql = sqlx::AssertSqlSafe(format!("SELECT {COLUMNS} FROM endpoint WHERE id = (live_lease()).endpoint_id"));
    let found: Option<Endpoint> = sqlx::query_as(sql).fetch_optional(&mut **tx).await?;
    Ok((me, found.ok_or_else(|| Error::conflict(NO_PINNED_MODEL))?))
}

/// The caller's transaction, their account, and the model this call of theirs goes to.
async fn open(app: &Gateway, caller: &Caller) -> Result<(Tx, Uuid, Endpoint)> {
    let mut tx = caller.begin(&app.db).await?;
    let (me, endpoint) = match caller {
        Caller::Session(_) => chosen(&mut tx).await?,
        Caller::Lease(_) => pinned(&mut tx).await?,
    };
    Ok((tx, me, endpoint))
}

async fn model_info(State(app): State<Arc<Gateway>>, caller: Caller) -> Result<Json<ModelInfo>> {
    let (_, _, endpoint) = open(&app, &caller).await?;
    let context_size = usize::try_from(endpoint.context_tokens).unwrap_or_default();
    Ok(Json(ModelInfo { context_size, vision: endpoint.vision }))
}

/// Refuses once either limit is reached, saying when it frees up. The database holds the record
/// and does the sums.
async fn check_usage(app: &Gateway, tx: &mut Tx) -> Result<()> {
    let (at,): (Option<time::OffsetDateTime>,) = sqlx::query_as("SELECT usage_free_at($1, $2)")
        .bind(app.limits.shared_tokens_per_5h)
        .bind(app.limits.shared_tokens_per_day)
        .fetch_one(&mut **tx)
        .await?;
    match at {
        Some(at) => Err(limit_reached(at)),
        None => Ok(()),
    }
}

fn limit_reached(at: time::OffsetDateTime) -> Error {
    let mut e = Error::new(Code::RateLimited, "You've reached the limit for the shared model.");
    e.retry_at = at.format(&time::format_description::well_known::Rfc3339).ok();
    e
}

/// Checks the limit and writes down the most the call should use. The database does both under
/// the person's own lock, so questions sent together cannot all pass. Gives the id to correct
/// afterwards.
async fn reserve_usage(app: &Gateway, caller: &Caller, tokens: u64) -> Result<Uuid> {
    let mut tx = caller.begin(&app.db).await?;
    let (id, at): (Option<Uuid>, Option<time::OffsetDateTime>) =
        sqlx::query_as("SELECT id, retry_at FROM reserve_usage($1, $2, $3)")
            .bind(i32::try_from(tokens).unwrap_or(i32::MAX))
            .bind(app.limits.shared_tokens_per_5h)
            .bind(app.limits.shared_tokens_per_day)
            .fetch_one(&mut *tx)
            .await?;
    if let Some(at) = at {
        return Err(limit_reached(at));
    }
    tx.commit().await?;
    id.ok_or_else(|| Error::internal("no usage record"))
}

/// Where an endpoint is, and whether a private address was allowed for it.
struct Route {
    base_url: String,
    url: url::Url,
    allowed: bool,
}

async fn route_to(tx: &mut Tx, endpoint: &Endpoint) -> Result<Route> {
    let (base_url, url) = netguard::normalize(&endpoint.base_url)?;
    let allowed = granted(tx, endpoint.account_id, &url).await?;
    Ok(Route { base_url, url, allowed })
}

fn lane_for(app: &Gateway, endpoint: &Endpoint) -> Arc<Lane> {
    let shared = endpoint.account_id.is_none();
    let slots = if shared { app.limits.shared_model_concurrency } else { app.limits.own_model_concurrency };
    // The lock is held only to look up or add an entry, so a poisoned one still holds a good map.
    let mut lanes = app.queues.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    lanes.entry(endpoint.id).or_insert_with(|| Arc::new(Lane::new(slots))).clone()
}

async fn wait_for_slot(app: &Gateway, lane: &Lane, caller: &Caller) -> Result<Slot> {
    let wait = Duration::from_secs(app.limits.model_wait_seconds);
    let slot = async {
        match caller {
            Caller::Session(_) => lane.question().await,
            Caller::Lease(_) => lane.job().await,
        }
    };
    let late = || if matches!(caller, Caller::Lease(_)) { gave_way() } else { down() };
    let slot = tokio::time::timeout(wait, slot).await.map_err(|_| late())?;
    slot.ok_or_else(|| Error::internal("a model's queue closed"))
}

/// One call to a person's chosen model, which runs to the end once it starts.
struct Chatting {
    app: Arc<Gateway>,
    caller: Caller,
    me: Uuid,
    endpoint: Endpoint,
    route: Route,
    request: ChatRequest,
    lane: Arc<Lane>,
}

impl Chatting {
    fn key(&self) -> Result<Option<String>> {
        let e = &self.endpoint;
        let Some(cipher) = &e.key_cipher else {
            return Ok(None);
        };
        let bound = model_key_binding(e.account_id, e.id, &e.base_url);
        Ok(Some(self.app.vault.decrypt(cipher, e.key_version.unwrap_or_default(), &bound)?))
    }

    /// For the shared model, writes down the most the call may use. None for a person's own.
    async fn reserve(&self, context: usize) -> Result<Option<Uuid>> {
        if self.endpoint.account_id.is_some() {
            return Ok(None);
        }
        let headroom = self.app.limits.reasoning_headroom_tokens;
        let prompt = prompt_tokens(&self.request, self.app.limits.picture_tokens);
        let room = allowance(&self.request, self.endpoint.reasoning, headroom, context, prompt);
        Ok(Some(reserve_usage(&self.app, &self.caller, prompt as u64 + u64::from(room)).await?))
    }

    /// Not under the caller's session, which may have ended while the model was working.
    async fn settle(&self, reservation: Option<Uuid>, spent: u64) -> Result<()> {
        if let Some(id) = reservation {
            let spent = i32::try_from(spent).unwrap_or(i32::MAX);
            sqlx::query("SELECT settle_usage($1, $2)").bind(id).bind(spent).execute(&self.app.db).await?;
        }
        Ok(())
    }

    fn log(&self, started: Instant, result: &Result<serde_json::Value>) {
        let shared = self.endpoint.account_id.is_none();
        yn_core::log::info(
            "model_call",
            serde_json::json!({"account_id": self.me, "shared": shared, "duration_ms": started.elapsed().as_millis() as u64,
                "error_code": result.as_ref().err().map(|e| e.code)}),
        );
    }

    /// Calls the model once. Also gives the tokens spent.
    async fn call_model(
        &self,
        client: &reqwest::Client,
        key: Option<&str>,
        context: usize,
    ) -> (Result<serde_json::Value>, u64) {
        let (base_url, model) = (&self.route.base_url, &self.endpoint.model);
        let (limits, reasoning) = (&self.app.limits, self.endpoint.reasoning);
        let target = Target { client, base_url, key, model, context, reasoning, picture_tokens: limits.picture_tokens };
        let retry_wait = Duration::from_secs(limits.model_retry_seconds);
        let bounds = Bounds {
            timeout: self.app.call_timeout(&self.caller, &self.request),
            max_reply: limits.model_reply_max_bytes(),
            retry_wait,
        };
        complete(&target, &self.request, limits.reasoning_headroom_tokens, bounds).await
    }

    /// A job's call to a person's own model with one slot is dropped when their question waits.
    /// Not the shared model's, where a dropped call would still be paid for.
    async fn call_in_turn(
        &self,
        client: &reqwest::Client,
        key: Option<&str>,
        context: usize,
    ) -> (Result<serde_json::Value>, u64) {
        let call = self.call_model(client, key, context);
        let own = self.endpoint.account_id.is_some();
        if !(own && self.lane.gives_way() && matches!(self.caller, Caller::Lease(_))) {
            return call.await;
        }
        self.lane.unless_asked(call).await.unwrap_or_else(|| (Err(gave_way()), 0))
    }

    async fn send(self) -> Result<ChatReply> {
        let key = self.key()?;
        let client = netguard::client(&self.route.url, self.route.allowed, &self.app.blocked).await?;
        let context = usize::try_from(self.endpoint.context_tokens).unwrap_or_default();
        let reservation = self.reserve(context).await?;
        let started = Instant::now();
        let (result, spent) = self.call_in_turn(&client, key.as_deref(), context).await;
        self.log(started, &result);
        self.settle(reservation, spent).await?;
        content(&result?).ok_or_else(|| unusable(UNREADABLE_REPLY))
    }
}

async fn chat(
    State(app): State<Arc<Gateway>>,
    caller: Caller,
    Body(request): Body<ChatRequest>,
) -> Result<Json<ChatReply>> {
    let (mut tx, me, endpoint) = open(&app, &caller).await?;
    if endpoint.account_id.is_none() {
        check_usage(&app, &mut tx).await?;
    }
    let route = route_to(&mut tx, &endpoint).await?;
    drop(tx);
    let lane = lane_for(&app, &endpoint);
    let slot = wait_for_slot(&app, &lane, &caller).await?;
    // Once sent, the call runs to the end even if the caller goes away, so its use is counted.
    let request_id = yn_core::log::REQUEST_ID.try_with(Clone::clone).unwrap_or_default();
    let call = Chatting { app, caller, me, endpoint, route, request, lane };
    let work = async move {
        let _slot = slot;
        call.send().await
    };
    let scoped =
        yn_core::log::REQUEST_ID.scope(request_id, yn_core::log::ACCOUNT.scope(std::cell::Cell::new(Some(me)), work));
    tokio::spawn(scoped).await.map_err(Error::internal)?.map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::header::LOCATION;
    use axum::response::IntoResponse;
    use std::sync::atomic::{AtomicUsize, Ordering};

    async fn serve(router: Router) -> std::net::SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        at
    }

    /// A server that answers every call with a redirect to `to`.
    async fn bouncing_to(to: String) -> std::net::SocketAddr {
        let bounce = post(move || {
            let to = to.clone();
            async move { (StatusCode::TEMPORARY_REDIRECT, [(LOCATION, to)]).into_response() }
        });
        serve(Router::new().route("/v1/chat/completions", bounce)).await
    }

    #[tokio::test]
    async fn a_redirect_is_never_followed() {
        static HITS: AtomicUsize = AtomicUsize::new(0);
        let count = post(|| async {
            HITS.fetch_add(1, Ordering::SeqCst);
            "{}"
        });
        let target = serve(Router::new().route("/v1/chat/completions", count)).await;
        let bounce = bouncing_to(format!("http://{target}/v1/chat/completions")).await;
        let url = netguard::normalize(&format!("http://{bounce}/v1")).unwrap().1;
        // The address is private, so the test holds a grant for it.
        let client = netguard::client(&url, true, &[]).await.unwrap();
        let bounds = Bounds { timeout: Duration::from_secs(5), max_reply: 1 << 20, retry_wait: Duration::ZERO };
        let reply = post_model(&client, &format!("http://{bounce}/v1"), None, &serde_json::json!({}), bounds).await;
        let Err(failed) = reply else { panic!("a redirect is not a reply") };
        assert_eq!(failed.error.code, Code::Upstream);
        assert_eq!(HITS.load(Ordering::SeqCst), 0, "the redirect target was called");
    }

    #[tokio::test]
    async fn a_name_that_resolves_to_a_private_address_needs_the_grant() {
        // DNS is asked once, then the connection is pinned to the checked address: a name that
        // points somewhere private is judged by where it points, whatever it is called.
        let url = netguard::normalize("http://localhost:11434/v1").unwrap().1;
        assert_eq!(netguard::client(&url, false, &[]).await.err().map(|e| e.code), Some(Code::Forbidden));
        assert!(netguard::client(&url, true, &[]).await.is_ok());
    }

    async fn probed(reply: &'static str, reasoning: bool) -> (Result<()>, serde_json::Value) {
        static SEEN: std::sync::Mutex<Option<serde_json::Value>> = std::sync::Mutex::new(None);
        let answer = post(move |axum::Json(body): axum::Json<serde_json::Value>| async move {
            *SEEN.lock().unwrap() = Some(body);
            ([(axum::http::header::CONTENT_TYPE, "application/json")], reply)
        });
        let at = serve(Router::new().route("/v1/chat/completions", answer)).await;
        let base = format!("http://{at}/v1");
        let client = netguard::client(&netguard::normalize(&base).unwrap().1, true, &[]).await.unwrap();
        let (base_url, key) = (&base, Some("k"));
        let target =
            Target { client: &client, base_url, key, model: "m", context: 128_000, reasoning, picture_tokens: 1 };
        let result = probe(&target, &yn_core::config::Limits::defaults().unwrap()).await;
        (result, SEEN.lock().unwrap().take().unwrap())
    }

    #[tokio::test]
    async fn a_reasoning_model_that_spends_the_test_call_thinking_still_saves() {
        let cut_short = r#"{"choices":[{"message":{"content":null},"finish_reason":"length"}]}"#;
        let (result, body) = probed(cut_short, true).await;
        result.unwrap();
        let limits = yn_core::config::Limits::defaults().unwrap();
        assert_eq!(body["max_completion_tokens"], limits.model_probe_tokens, "no headroom for a test call");
    }

    #[tokio::test]
    async fn something_that_is_not_a_chat_model_does_not_save() {
        let (result, _) = probed(r#"{"hello":"world"}"#, false).await;
        assert_eq!(result.unwrap_err().code, Code::Upstream);
    }
}

#[cfg(test)]
mod refusals {
    use super::*;
    use yn_core::error::Code;

    #[test]
    fn a_message_with_a_picture_is_text_then_each_picture_after_its_label() {
        let image = Image { label: "Picture of E1:".into(), media_type: "image/png".into(), data: "AAAA".into() };
        let mut message = ChatMessage::new("user", "q");
        assert_eq!(message_body(&message), serde_json::json!({"role": "user", "content": "q"}));
        message.images = vec![image];
        let parts = serde_json::json!([{"type": "text", "text": "q"}, {"type": "text", "text": "Picture of E1:"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}]);
        assert_eq!(message_body(&message), serde_json::json!({"role": "user", "content": parts}));
        let request = ChatRequest { messages: vec![message], max_tokens: 1, temperature: 0.0, schema: None };
        assert_eq!(prompt_tokens(&request, 100), 101);
    }

    #[test]
    fn a_models_status_says_whose_fault_it_is() {
        assert!(refusal_for(200).is_none());
        for status in [401, 403, 404, 400, 422, 302] {
            assert_eq!(refusal_for(status).unwrap().code, Code::Upstream, "{status}");
        }
        for status in [429, 500, 503] {
            assert_eq!(refusal_for(status).unwrap().code, Code::Unavailable, "{status}");
        }
    }

    #[test]
    fn a_failure_is_billed_only_when_the_model_may_have_worked() {
        assert!(!unpaid(down()).billed);
        assert!(paid(down()).billed);
        assert_eq!(paid(unusable("x")).error.code, Code::Upstream);
    }
}

#[cfg(test)]
mod rate_limits {
    use super::*;
    use axum::response::IntoResponse;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const REPLY: &str = r#"{"choices":[{"message":{"content":"OK"},"finish_reason":"stop"}]}"#;

    /// A model that answers 429 to its first `limited` calls, and the count of calls made.
    async fn limiting(limited: usize) -> (String, Arc<AtomicUsize>) {
        let hits = Arc::new(AtomicUsize::new(0));
        let count = hits.clone();
        let answer = post(move || {
            let n = count.fetch_add(1, Ordering::SeqCst);
            async move {
                let status = if n < limited { StatusCode::TOO_MANY_REQUESTS } else { StatusCode::OK };
                (status, REPLY).into_response()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let router = Router::new().route("/v1/chat/completions", answer);
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (base, hits)
    }

    async fn call(limited: usize, timeout: u64, wait: u64) -> (Result<serde_json::Value>, usize) {
        let (base, hits) = limiting(limited).await;
        let client = netguard::client(&netguard::normalize(&base).unwrap().1, true, &[]).await.unwrap();
        let bounds = Bounds {
            timeout: Duration::from_millis(timeout),
            max_reply: 1 << 20,
            retry_wait: Duration::from_millis(wait),
        };
        let reply = post_retrying(&client, &base, None, &serde_json::json!({}), bounds).await;
        (reply.map_err(|f| f.error), hits.load(Ordering::SeqCst))
    }

    #[tokio::test]
    async fn a_rate_limited_model_is_tried_once_more() {
        let (reply, hits) = call(1, 5000, 10).await;
        assert!(reply.is_ok() && hits == 2, "{hits}");
        let (reply, hits) = call(2, 5000, 10).await;
        let error = reply.unwrap_err();
        assert_eq!((error.code, error.message.as_str(), hits), (Code::Unavailable, RATE_LIMITED, 2));
    }

    #[tokio::test]
    async fn there_is_no_retry_when_the_wait_would_pass_the_calls_time_limit() {
        let (reply, hits) = call(1, 1000, 2000).await;
        assert_eq!((reply.unwrap_err().message.as_str(), hits), (RATE_LIMITED, 1));
    }

    #[tokio::test]
    async fn saving_a_rate_limited_model_says_it_is_rate_limited() {
        let (base, hits) = limiting(usize::MAX).await;
        let client = netguard::client(&netguard::normalize(&base).unwrap().1, true, &[]).await.unwrap();
        let (base_url, reasoning) = (&base, false);
        let target =
            Target { client: &client, base_url, key: None, model: "m", context: 8000, reasoning, picture_tokens: 1 };
        let mut limits = yn_core::config::Limits::defaults().unwrap();
        limits.model_retry_seconds = 0;
        let error = probe(&target, &limits).await.unwrap_err();
        assert_eq!((error.message.as_str(), hits.load(Ordering::SeqCst)), (RATE_LIMITED, 2));
        assert_eq!(busy(StatusCode::SERVICE_UNAVAILABLE.as_u16()).message, down().message);
    }
}
