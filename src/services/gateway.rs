//! Your models, and every call to them. The only service that reads model keys or connects to a
//! model. Two listeners: `management` behind the proxy, `internal` for the api only.

use crate::db::{self, Tx};
use crate::error::{Code, Dependency, Error, Result};
use crate::llm::{ChatMessage, ChatReply, ChatRequest, estimate_tokens};
use crate::netguard::{self, Range};
use crate::vault::Vault;
use crate::web::{Body, Session, clean_line};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use uuid::Uuid;

const REFUSED: &str = "The model refused the request.";

pub struct Gateway {
    pub db: PgPool,
    pub vault: Vault,
    pub blocked: Vec<Range>,
    pub limits: crate::config::Limits,
    /// Calls in progress per model (one gateway replica).
    queues: Mutex<HashMap<Uuid, Arc<Semaphore>>>,
}

impl Gateway {
    #[expect(clippy::panic, reason = "an unreadable blocked range would leave the address guard open; stop at startup")]
    pub fn new(db: PgPool, vault: Vault, limits: &crate::config::Limits) -> Self {
        Self {
            db,
            vault,
            blocked: limits
                .blocked_ranges
                .iter()
                .map(|r| Range::parse(r).unwrap_or_else(|| panic!("bad blocked range {r}")))
                .collect(),
            limits: limits.clone(),
            queues: Mutex::default(),
        }
    }

    fn call_timeout(&self) -> Duration {
        Duration::from_secs(self.limits.model_call_seconds)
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
    crate::log::set_account(id);
    Ok(id)
}

async fn list(State(app): State<Arc<Gateway>>, Session(token): Session) -> Result<Json<serde_json::Value>> {
    let mut tx = db::as_session(&app.db, &token).await?;
    let me = account(&mut tx).await?;
    let all: Vec<Endpoint> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT {COLUMNS} FROM endpoint ORDER BY created_at")))
            .fetch_all(&mut *tx)
            .await?;
    let (choice, chosen): (String, Option<Uuid>) =
        sqlx::query_as("SELECT model_choice, chosen_endpoint FROM account WHERE id = $1")
            .bind(me)
            .fetch_one(&mut *tx)
            .await?;
    let (admin,): (bool,) = sqlx::query_as("SELECT is_recent_admin()").fetch_one(&mut *tx).await?;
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

/// One request to the model, with the response bounded. Error bodies are never read into logs.
async fn post_model(
    client: &reqwest::Client,
    base_url: &str,
    key: Option<&str>,
    body: &serde_json::Value,
    timeout: Duration,
    max_reply: usize,
) -> std::result::Result<serde_json::Value, Failed> {
    let down = || Error::unavailable(Dependency::ChatModel);
    let unusable = |m: &str| Error::upstream(Dependency::ChatModel, m);
    let unpaid = |error| Failed { error, billed: false };
    let paid = |error| Failed { error, billed: true };
    let mut request = client.post(format!("{base_url}/chat/completions")).timeout(timeout).json(body);
    if let Some(key) = key {
        request = request.bearer_auth(key);
    }
    let mut response =
        request.send().await.map_err(|e| Failed { billed: e.is_timeout() && !e.is_connect(), error: down() })?;
    let status = response.status().as_u16();
    match status {
        200 => {}
        401 | 403 => return Err(unpaid(unusable("The model rejected the key."))),
        404 => return Err(unpaid(unusable("No model was found at that URL with that name."))),
        429 | 500..=599 => return Err(unpaid(down())),
        400 | 422 => return Err(unpaid(unusable(REFUSED))),
        _ => return Err(unpaid(unusable("The model returned an unexpected response."))),
    }
    let mut bytes = Vec::new();
    while let Some(part) = response.chunk().await.map_err(|_| paid(down()))? {
        bytes.extend_from_slice(&part);
        if bytes.len() > max_reply {
            return Err(paid(unusable("The model's reply was too large.")));
        }
    }
    serde_json::from_slice(&bytes).map_err(|_| paid(unusable("The model's reply couldn't be read.")))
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

fn prompt_tokens(request: &ChatRequest) -> usize {
    request.messages.iter().map(|m| estimate_tokens(&m.content)).sum()
}

/// The one request format: OpenAI-compatible chat completions. Every model is assumed to take a
/// JSON schema. A reasoning model takes the newer name for the reply cap and no temperature.
fn request_body(model: &str, request: &ChatRequest, reasoning: bool, cap: u32) -> serde_json::Value {
    let mut body = serde_json::json!({"model": model, "messages": request.messages});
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
}

/// Sends the request once. Also gives the tokens spent.
async fn complete(
    to: &Target<'_>,
    request: &ChatRequest,
    headroom: u32,
    timeout: Duration,
    max_reply: usize,
) -> (Result<serde_json::Value>, u64) {
    let prompt = prompt_tokens(request);
    let cap = allowance(request, to.reasoning, headroom, to.context, prompt);
    let body = request_body(to.model, request, to.reasoning, cap);
    match post_model(to.client, to.base_url, to.key, &body, timeout, max_reply).await {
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
async fn probe(to: &Target<'_>, limits: &crate::config::Limits) -> Result<()> {
    let request = ChatRequest {
        messages: vec![ChatMessage { role: "user".into(), content: "Reply with OK.".into() }],
        max_tokens: limits.model_probe_tokens,
        temperature: 0.0,
        schema: None,
    };
    let reply = complete(
        to,
        &request,
        limits.reasoning_headroom_tokens,
        Duration::from_secs(limits.model_probe_seconds),
        limits.model_reply_max_bytes(),
    )
    .await
    .0?;
    content(&reply)
        .map(|_| ())
        .ok_or_else(|| Error::upstream(Dependency::ChatModel, "That isn't an OpenAI-compatible chat model."))
}

fn binding(owner: Option<Uuid>, id: Uuid, base_url: &str) -> String {
    let owner = owner.map_or("shared".to_owned(), |o| o.to_string());
    format!("{owner}|{id}|{base_url}")
}

/// Checks the URL, tries the model, encrypts the key and saves. `old` is the row being changed.
async fn save(app: &Gateway, token: &str, owner: Option<Uuid>, old: Option<Endpoint>, new: Settings) -> Result<View> {
    let limits = &app.limits;
    let name = clean_line(&new.name, limits.model_name_chars)?;
    let model = clean_line(&new.model, limits.model_id_chars)?;
    if !(limits.min_model_context..=limits.max_model_context).contains(&new.context_size) {
        return Err(Error::invalid(format!(
            "The context size must be between {} and {} tokens.",
            limits.min_model_context, limits.max_model_context
        )));
    }
    let (base_url, url) = netguard::normalize(&new.base_url)?;
    let id = old.as_ref().map_or_else(Uuid::new_v4, |o| o.id);
    let kept = match &old {
        Some(o) if new.key.is_none() && o.key_cipher.is_some() => {
            if o.base_url != base_url {
                return Err(Error::invalid("Enter the key again, because the URL changed."));
            }
            Some(app.vault.decrypt(
                o.key_cipher.as_deref().unwrap_or_default(),
                o.key_version.unwrap_or_default(),
                &binding(owner, id, &o.base_url),
            )?)
        }
        _ => None,
    };
    let key = new.key.filter(|k| !k.is_empty()).or(kept);

    let mut tx = db::as_session(&app.db, token).await?;
    let allowed = granted(&mut tx, owner, &url).await?;
    drop(tx); // No transaction is held open while calling out.
    let client = netguard::client(&url, allowed, &app.blocked).await?;
    let context = usize::try_from(new.context_size).unwrap_or_default();
    let target = Target {
        client: &client,
        base_url: &base_url,
        key: key.as_deref(),
        model: &model,
        context,
        reasoning: new.reasoning,
    };
    probe(&target, limits).await?;

    let sealed = key.map(|k| app.vault.encrypt(&k, &binding(owner, id, &base_url))).transpose()?;
    let (cipher, version) = sealed.unzip();
    let mut tx = db::as_session(&app.db, token).await?;
    let sql = if old.is_some() {
        "UPDATE endpoint SET name = $3, base_url = $4, model = $5, context_tokens = $6, vision = $7,
         reasoning = $11, key_cipher = $8, key_version = $9, revision = revision + 1
         WHERE id = $1 AND account_id IS NOT DISTINCT FROM $2 AND revision = $10"
    } else {
        "INSERT INTO endpoint (id, account_id, name, base_url, model, context_tokens, vision, reasoning,
         key_cipher, key_version) SELECT $1, $2, $3, $4, $5, $6, $7, $11, $8, $9 WHERE $10 IS NOT NULL"
    };
    let done = sqlx::query(sql)
        .bind(id)
        .bind(owner)
        .bind(&name)
        .bind(&base_url)
        .bind(&model)
        .bind(new.context_size)
        .bind(new.vision)
        .bind(cipher)
        .bind(version)
        .bind(old.as_ref().map_or(0, |o| new.revision.unwrap_or(o.revision)))
        .bind(new.reasoning)
        .execute(&mut *tx)
        .await?;
    if done.rows_affected() != 1 {
        return Err(Error::conflict("That model was changed elsewhere. Reload and try again."));
    }
    let saved: Endpoint = sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT {COLUMNS} FROM endpoint WHERE id = $1")))
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(saved.into())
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
    crate::log::info("shared_model_set", serde_json::json!({"target_id": view.id}));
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
    let (choice, id): (String, Option<Uuid>) =
        sqlx::query_as("SELECT model_choice, chosen_endpoint FROM account WHERE id = $1")
            .bind(me)
            .fetch_one(&mut **tx)
            .await?;
    let found: Option<Endpoint> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM endpoint WHERE CASE WHEN $1 = 'shared' THEN account_id IS NULL ELSE id = $2 END"
    )))
    .bind(&choice)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    let endpoint = found.ok_or_else(|| Error::conflict("Choose a model in Settings before asking."))?;
    Ok((me, endpoint))
}

async fn model_info(State(app): State<Arc<Gateway>>, Session(token): Session) -> Result<Json<serde_json::Value>> {
    let mut tx = db::as_session(&app.db, &token).await?;
    let (_, endpoint) = chosen(&mut tx).await?;
    Ok(Json(serde_json::json!({"context_size": endpoint.context_tokens})))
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
async fn reserve_usage(app: &Gateway, token: &str, tokens: u64) -> Result<Uuid> {
    let mut tx = db::as_session(&app.db, token).await?;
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

async fn chat(
    State(app): State<Arc<Gateway>>,
    Session(token): Session,
    Body(request): Body<ChatRequest>,
) -> Result<Json<ChatReply>> {
    let mut tx = db::as_session(&app.db, &token).await?;
    let (me, endpoint) = chosen(&mut tx).await?;
    let shared = endpoint.account_id.is_none();
    if shared {
        check_usage(&app, &mut tx).await?;
    }
    let (base_url, url) = netguard::normalize(&endpoint.base_url)?;
    let allowed = granted(&mut tx, endpoint.account_id, &url).await?;
    drop(tx);

    #[expect(clippy::expect_used, reason = "the lock is held only to look up or add a map entry, which cannot panic")]
    let queue = app
        .queues
        .lock()
        .expect("the lock is never poisoned")
        .entry(endpoint.id)
        .or_insert_with(|| {
            let slots = if shared { app.limits.shared_model_concurrency } else { app.limits.own_model_concurrency };
            Arc::new(Semaphore::new(slots.max(1)))
        })
        .clone();
    let slot = tokio::time::timeout(Duration::from_secs(app.limits.model_wait_seconds), queue.acquire_owned())
        .await
        .map_err(|_| Error::unavailable(Dependency::ChatModel))?
        .map_err(Error::internal)?;

    // Once sent, the call runs to the end even if the caller goes away, so its use is counted.
    let request_id = crate::log::REQUEST_ID.try_with(Clone::clone).unwrap_or_default();
    let call = crate::log::REQUEST_ID.scope(
        request_id,
        crate::log::ACCOUNT.scope(std::cell::Cell::new(Some(me)), async move {
            let _slot = slot;
            send_chat(&app, &token, me, endpoint, &base_url, &url, allowed, request).await
        }),
    );
    tokio::spawn(call).await.map_err(Error::internal)?.map(Json)
}

#[allow(clippy::too_many_arguments)]
async fn send_chat(
    app: &Gateway,
    token: &str,
    me: Uuid,
    endpoint: Endpoint,
    base_url: &str,
    url: &url::Url,
    allowed: bool,
    request: ChatRequest,
) -> Result<ChatReply> {
    let shared = endpoint.account_id.is_none();
    let key = match &endpoint.key_cipher {
        Some(cipher) => Some(app.vault.decrypt(
            cipher,
            endpoint.key_version.unwrap_or_default(),
            &binding(endpoint.account_id, endpoint.id, &endpoint.base_url),
        )?),
        None => None,
    };
    let client = netguard::client(url, allowed, &app.blocked).await?;
    let context = usize::try_from(endpoint.context_tokens).unwrap_or_default();
    let headroom = app.limits.reasoning_headroom_tokens;
    let reservation = if shared {
        let prompt = prompt_tokens(&request);
        let most = prompt as u64 + u64::from(allowance(&request, endpoint.reasoning, headroom, context, prompt));
        Some(reserve_usage(app, token, most).await?)
    } else {
        None
    };

    let started = Instant::now();
    let target = Target {
        client: &client,
        base_url,
        key: key.as_deref(),
        model: &endpoint.model,
        context,
        reasoning: endpoint.reasoning,
    };
    let (result, spent) =
        complete(&target, &request, headroom, app.call_timeout(), app.limits.model_reply_max_bytes()).await;
    crate::log::info(
        "model_call",
        serde_json::json!({"account_id": me, "shared": shared, "duration_ms": started.elapsed().as_millis() as u64,
            "error_code": result.as_ref().err().map(|e| e.code)}),
    );
    // Not under the caller's session, which may have ended while the model was working.
    if let Some(id) = reservation {
        sqlx::query("SELECT settle_usage($1, $2)")
            .bind(id)
            .bind(i32::try_from(spent).unwrap_or(i32::MAX))
            .execute(&app.db)
            .await?;
    }
    content(&result?).ok_or_else(|| Error::upstream(Dependency::ChatModel, "The model's reply couldn't be read."))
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

    #[tokio::test]
    async fn a_redirect_is_never_followed() {
        static HITS: AtomicUsize = AtomicUsize::new(0);
        let target = serve(Router::new().route(
            "/v1/chat/completions",
            post(|| async {
                HITS.fetch_add(1, Ordering::SeqCst);
                "{}"
            }),
        ))
        .await;
        let to = format!("http://{target}/v1/chat/completions");
        let bounce = serve(Router::new().route(
            "/v1/chat/completions",
            post(move || {
                let to = to.clone();
                async move { (StatusCode::TEMPORARY_REDIRECT, [(LOCATION, to)]).into_response() }
            }),
        ))
        .await;
        let url = netguard::normalize(&format!("http://{bounce}/v1")).unwrap().1;
        // The address is private, so the test holds a grant for it.
        let client = netguard::client(&url, true, &[]).await.unwrap();
        let reply = post_model(
            &client,
            &format!("http://{bounce}/v1"),
            None,
            &serde_json::json!({}),
            Duration::from_secs(5),
            1 << 20,
        )
        .await;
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
}
