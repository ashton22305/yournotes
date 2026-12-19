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

const MAX_REPLY_BYTES: usize = 4 * 1024 * 1024;
const REFUSED: &str = "The model refused the request.";
/// Models that think spend part of their reply allowance on it, so they are given room.
const REASONING_HEADROOM: u32 = 8000;

pub struct Gateway {
    pub db: PgPool,
    pub vault: Vault,
    pub blocked: Vec<Range>,
    pub call_timeout: Duration,
    pub wait_timeout: Duration,
    pub tokens_per_5h: i64,
    pub tokens_per_day: i64,
    pub shared_concurrency: usize,
    /// Calls in progress per model (one gateway replica).
    queues: Mutex<HashMap<Uuid, Arc<Semaphore>>>,
    /// What models, by id and revision, have turned out to need. Relearnt after a restart.
    quirks: Mutex<HashMap<(Uuid, i32), Quirks>>,
}

impl Gateway {
    pub fn new(db: PgPool, vault: Vault, limits: &crate::config::Limits) -> Self {
        Self {
            db,
            vault,
            blocked: limits
                .blocked_ranges
                .iter()
                .map(|r| Range::parse(r).unwrap_or_else(|| panic!("bad blocked range {r}")))
                .collect(),
            call_timeout: Duration::from_secs(limits.model_call_seconds),
            wait_timeout: Duration::from_secs(limits.model_wait_seconds),
            tokens_per_5h: limits.shared_tokens_per_5h,
            tokens_per_day: limits.shared_tokens_per_day,
            shared_concurrency: limits.shared_model_concurrency.max(1),
            queues: Mutex::default(),
            quirks: Mutex::default(),
        }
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
    Router::new()
        .route("/internal/model", get(model_info))
        .route("/internal/chat", post(chat))
        .with_state(state)
}

#[derive(sqlx::FromRow, Clone)]
struct Endpoint {
    id: Uuid,
    account_id: Option<Uuid>,
    name: String,
    base_url: String,
    model: String,
    context_tokens: i32,
    json_schema: bool,
    vision: bool,
    key_cipher: Option<Vec<u8>>,
    key_version: Option<i32>,
    revision: i32,
}

const COLUMNS: &str = "id, account_id, name, base_url, model, context_tokens, json_schema, vision, key_cipher, key_version, revision";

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
            capabilities: serde_json::json!({"json_schema": e.json_schema, "vision": e.vision}),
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
    /// Absent: keep the stored key. Empty: no key.
    key: Option<String>,
    revision: Option<i32>,
}

async fn account(tx: &mut Tx) -> Result<Uuid> {
    let (id,): (Option<Uuid>,) = sqlx::query_as("SELECT current_account()").fetch_one(&mut **tx).await?;
    id.ok_or_else(Error::unauthenticated)
}

async fn list(State(app): State<Arc<Gateway>>, Session(token): Session) -> Result<Json<serde_json::Value>> {
    let mut tx = db::as_session(&app.db, &token).await?;
    let me = account(&mut tx).await?;
    let all: Vec<Endpoint> = sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT {COLUMNS} FROM endpoint ORDER BY created_at")))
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
) -> std::result::Result<serde_json::Value, Failed> {
    let down = || Error::unavailable(Dependency::ChatModel);
    let unusable = |m: &str| Error::upstream(Dependency::ChatModel, m);
    let unpaid = |error| Failed { error, billed: false };
    let paid = |error| Failed { error, billed: true };
    let mut request = client.post(format!("{base_url}/chat/completions")).timeout(timeout).json(body);
    if let Some(key) = key {
        request = request.bearer_auth(key);
    }
    let mut response = request
        .send()
        .await
        .map_err(|e| Failed { billed: e.is_timeout() && !e.is_connect(), error: down() })?;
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
        if bytes.len() > MAX_REPLY_BYTES {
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

/// What a model has turned out to need.
#[derive(Clone, Copy, Default)]
struct Quirks {
    /// Another name for the reply cap, and no temperature, as OpenAI's reasoning models take.
    newer: bool,
    /// More reply allowance than asked for, because it thinks first.
    roomy: bool,
}

/// The reply cap to send. Extra room never takes prompt and reply past the model's context.
fn allowance(request: &ChatRequest, quirks: Quirks, context: usize, prompt: usize) -> u32 {
    if !quirks.roomy {
        return request.max_tokens;
    }
    let free = u32::try_from(context.saturating_sub(prompt)).unwrap_or(u32::MAX);
    (request.max_tokens + REASONING_HEADROOM).min(free).max(request.max_tokens)
}

fn prompt_tokens(request: &ChatRequest) -> usize {
    request.messages.iter().map(|m| estimate_tokens(&m.content)).sum()
}

fn request_body(model: &str, request: &ChatRequest, json_schema: bool, newer: bool, cap: u32) -> serde_json::Value {
    let mut body = serde_json::json!({"model": model, "messages": request.messages});
    if newer {
        body["max_completion_tokens"] = cap.into();
    } else {
        body["max_tokens"] = cap.into();
        body["temperature"] = serde_json::json!(request.temperature);
    }
    if let (Some(schema), true) = (&request.schema, json_schema) {
        body["response_format"] =
            serde_json::json!({"type": "json_schema", "json_schema": {"name": "reply", "strict": true, "schema": schema}});
    }
    body
}

/// Who to call, and how much it can hold.
struct Target<'a> {
    client: &'a reqwest::Client,
    base_url: &'a str,
    key: Option<&'a str>,
    model: &'a str,
    context: usize,
}

/// Sends the request the usual way first, and adapts: to the newer form if it is refused, and to
/// more room if the reply is cut off. Also gives the tokens spent over all attempts.
async fn complete(
    to: &Target<'_>,
    request: &ChatRequest,
    json_schema: bool,
    quirks: &mut Quirks,
    timeout: Duration,
) -> (Result<serde_json::Value>, u64) {
    let prompt = prompt_tokens(request);
    let (mut trying, mut spent, mut cut) = (*quirks, 0u64, None);
    loop {
        let cap = allowance(request, trying, to.context, prompt);
        let body = request_body(to.model, request, json_schema, trying.newer, cap);
        match post_model(to.client, to.base_url, to.key, &body, timeout).await {
            Ok(reply) => {
                let out = content(&reply);
                let estimate = prompt + out.as_ref().map_or(0, |o| estimate_tokens(&o.content));
                spent += reply["usage"]["total_tokens"].as_u64().unwrap_or(estimate as u64);
                if out.is_some_and(|o| o.truncated) && !trying.roomy {
                    trying.roomy = true;
                    cut = Some(reply);
                    continue;
                }
                *quirks = trying;
                return (Ok(reply), spent);
            }
            Err(failed) => {
                if failed.billed {
                    spent += prompt as u64 + u64::from(cap);
                }
                if !trying.newer && failed.error.message == REFUSED {
                    trying = Quirks { newer: true, roomy: true };
                    continue;
                }
                // A retry for more room that fails leaves the cut-off reply as the answer.
                return (cut.ok_or(failed.error), spent);
            }
        }
    }
}

/// A test call with synthetic input, which also learns whether the model takes a JSON schema.
/// Vision is not probed until something needs it.
async fn probe(to: &Target<'_>) -> Result<bool> {
    let ask = |content: &str, schema| ChatRequest {
        messages: vec![ChatMessage { role: "user".into(), content: content.into() }],
        max_tokens: 30,
        temperature: 0.0,
        schema,
    };
    let timeout = Duration::from_secs(30);
    let mut quirks = Quirks::default();
    let reply = complete(to, &ask("Reply with OK.", None), false, &mut quirks, timeout).await.0?;
    content(&reply).ok_or_else(|| Error::upstream(Dependency::ChatModel, "That isn't an OpenAI-compatible chat model."))?;
    let schema = serde_json::json!({"type": "object", "additionalProperties": false, "required": ["ok"],
        "properties": {"ok": {"type": "boolean"}}});
    let request = ask("Reply with JSON: {\"ok\": true}", Some(schema));
    Ok(complete(to, &request, true, &mut quirks, timeout)
        .await
        .0
        .ok()
        .and_then(|r| content(&r))
        .is_some_and(|r| serde_json::from_str::<serde_json::Value>(r.content.trim()).is_ok_and(|v| v["ok"].is_boolean())))
}

fn binding(owner: Option<Uuid>, id: Uuid, base_url: &str) -> String {
    let owner = owner.map_or("shared".to_owned(), |o| o.to_string());
    format!("{owner}|{id}|{base_url}")
}

/// Checks the URL, tries the model, encrypts the key and saves. `old` is the row being changed.
async fn save(app: &Gateway, token: &str, owner: Option<Uuid>, old: Option<Endpoint>, new: Settings) -> Result<View> {
    let name = clean_line(&new.name, 100)?;
    let model = clean_line(&new.model, 200)?;
    if !(4096..=2_000_000).contains(&new.context_size) {
        return Err(Error::invalid("The context size must be between 4,096 and 2,000,000 tokens."));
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
    let target = Target { client: &client, base_url: &base_url, key: key.as_deref(), model: &model, context };
    let json_schema = probe(&target).await?;

    let sealed = key.map(|k| app.vault.encrypt(&k, &binding(owner, id, &base_url))).transpose()?;
    let (cipher, version) = sealed.unzip();
    let mut tx = db::as_session(&app.db, token).await?;
    let sql = if old.is_some() {
        "UPDATE endpoint SET name = $3, base_url = $4, model = $5, context_tokens = $6, json_schema = $7,
         vision = false, key_cipher = $8, key_version = $9, revision = revision + 1
         WHERE id = $1 AND account_id IS NOT DISTINCT FROM $2 AND revision = $10"
    } else {
        "INSERT INTO endpoint (id, account_id, name, base_url, model, context_tokens, json_schema, vision,
         key_cipher, key_version) SELECT $1, $2, $3, $4, $5, $6, $7, false, $8, $9 WHERE $10 IS NOT NULL"
    };
    let done = sqlx::query(sql)
        .bind(id)
        .bind(owner)
        .bind(&name)
        .bind(&base_url)
        .bind(&model)
        .bind(new.context_size)
        .bind(json_schema)
        .bind(cipher)
        .bind(version)
        .bind(old.as_ref().map_or(0, |o| new.revision.unwrap_or(o.revision)))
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

async fn add(State(app): State<Arc<Gateway>>, Session(token): Session, Body(new): Body<Settings>) -> Result<(StatusCode, Json<View>)> {
    let mut tx = db::as_session(&app.db, &token).await?;
    let me = account(&mut tx).await?;
    let (count,): (i64,) = sqlx::query_as("SELECT count(*) FROM endpoint WHERE account_id = $1")
        .bind(me)
        .fetch_one(&mut *tx)
        .await?;
    drop(tx);
    if count >= 20 {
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

async fn set_shared(State(app): State<Arc<Gateway>>, Session(token): Session, Body(new): Body<Settings>) -> Result<Json<View>> {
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

/// Refuses once either limit is reached, saying when it frees up.
async fn check_usage(app: &Gateway, tx: &mut Tx, me: Uuid) -> Result<()> {
    // With both limits reached, the later of the two times is the true one.
    let mut latest: Option<time::OffsetDateTime> = None;
    for (hours, limit) in [(5, app.tokens_per_5h), (24, app.tokens_per_day)] {
        // The moment enough of the oldest use leaves the window to drop below the limit.
        let free: Option<(time::OffsetDateTime,)> = sqlx::query_as(
            "SELECT used_at + make_interval(hours => $2) FROM (
               SELECT used_at, sum(tokens) OVER (ORDER BY used_at DESC) AS newer FROM shared_usage
               WHERE account_id = $1 AND used_at > now() - make_interval(hours => $2)) u
             WHERE newer >= $3 ORDER BY used_at DESC LIMIT 1",
        )
        .bind(me)
        .bind(hours)
        .bind(limit)
        .fetch_optional(&mut **tx)
        .await?;
        latest = latest.max(free.map(|(at,)| at));
    }
    if let Some(at) = latest {
        let mut e = Error::new(Code::RateLimited, "You've reached the limit for the shared model.");
        e.retry_at = at.format(&time::format_description::well_known::Rfc3339).ok();
        return Err(e);
    }
    Ok(())
}

/// Checks the limit and writes down the most the call should use, one question at a time, so that
/// questions sent together cannot all pass. Gives the id to correct afterwards.
async fn reserve_usage(app: &Gateway, token: &str, me: Uuid, tokens: u64) -> Result<Uuid> {
    let mut tx = db::as_session(&app.db, token).await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))")
        .bind(me)
        .execute(&mut *tx)
        .await?;
    check_usage(app, &mut tx, me).await?;
    let (id,): (Uuid,) = sqlx::query_as("INSERT INTO shared_usage (account_id, tokens) VALUES ($1, $2) RETURNING id")
        .bind(me)
        .bind(i32::try_from(tokens).unwrap_or(i32::MAX))
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(id)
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
        check_usage(&app, &mut tx, me).await?;
    }
    let (base_url, url) = netguard::normalize(&endpoint.base_url)?;
    let allowed = granted(&mut tx, endpoint.account_id, &url).await?;
    drop(tx);

    let queue = app
        .queues
        .lock()
        .expect("the lock is never poisoned")
        .entry(endpoint.id)
        .or_insert_with(|| Arc::new(Semaphore::new(if shared { app.shared_concurrency } else { 1 })))
        .clone();
    let slot = tokio::time::timeout(app.wait_timeout, queue.acquire_owned())
        .await
        .map_err(|_| Error::unavailable(Dependency::ChatModel))?
        .map_err(Error::internal)?;

    // Once sent, the call runs to the end even if the caller goes away, so its use is counted.
    let request_id = crate::log::REQUEST_ID.try_with(Clone::clone).unwrap_or_default();
    let call = crate::log::REQUEST_ID.scope(request_id, async move {
        let _slot = slot;
        send_chat(&app, &token, me, endpoint, &base_url, &url, allowed, request).await
    });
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
    mut request: ChatRequest,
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
    // Without schema support the shape is asked for in words and checked by the caller.
    if let (Some(schema), false, Some(system)) = (&request.schema, endpoint.json_schema, request.messages.first_mut()) {
        system.content.push_str(&format!("\nReply with JSON matching this schema and nothing else: {schema}"));
    }
    let version = (endpoint.id, endpoint.revision);
    let mut quirks = app.quirks.lock().expect("the lock is never poisoned").get(&version).copied().unwrap_or_default();
    let context = usize::try_from(endpoint.context_tokens).unwrap_or_default();
    let reservation = if shared {
        let prompt = prompt_tokens(&request);
        let most = prompt as u64 + u64::from(allowance(&request, quirks, context, prompt));
        Some(reserve_usage(app, token, me, most).await?)
    } else {
        None
    };

    let started = Instant::now();
    let target = Target { client: &client, base_url, key: key.as_deref(), model: &endpoint.model, context };
    let (result, spent) = complete(&target, &request, endpoint.json_schema, &mut quirks, app.call_timeout).await;
    app.quirks.lock().expect("the lock is never poisoned").insert(version, quirks);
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
