//! Stands in for Entra (sign-in and account management), a chat model and an embedding API in
//! tests. Only built with the `testkit` feature. It trusts anyone who types an email address.

use axum::body::Bytes;
use axum::extract::{Form, Path, Query, State};
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use rsa::pkcs1::EncodeRsaPrivateKey;
use rsa::traits::PublicKeyParts;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

struct Fake {
    /// What services call.
    internal: String,
    /// What the browser is sent to.
    public: String,
    key: EncodingKey,
    jwk: Value,
    /// code -> (email, nonce, client id)
    codes: Mutex<HashMap<String, (String, String, String)>>,
    /// oid -> enabled
    users: Mutex<HashMap<String, bool>>,
    /// Pages for links to fetch, as a test last set them.
    pages: Mutex<HashMap<String, Bytes>>,
}

/// A lock that a panicking test elsewhere cannot make unusable.
fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

fn oid(email: &str) -> String {
    let digest = Sha256::digest(email.to_lowercase().as_bytes());
    digest[..16].iter().map(|b| format!("{b:02x}")).collect()
}

async fn discovery(State(f): State<Arc<Fake>>) -> Json<Value> {
    Json(json!({
        "issuer": f.internal,
        "authorization_endpoint": format!("{}/authorize", f.public),
        "token_endpoint": format!("{}/token", f.internal),
        "jwks_uri": format!("{}/keys", f.internal),
    }))
}

async fn keys(State(f): State<Arc<Fake>>) -> Json<Value> {
    Json(json!({"keys": [f.jwk]}))
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;")
}

fn sign_in_page(q: &HashMap<String, String>) -> Response {
    let hidden: String = q
        .iter()
        .map(|(k, v)| format!("<input type=\"hidden\" name=\"{}\" value=\"{}\">", escape(k), escape(v)))
        .collect();
    Html(format!(
        "<!doctype html><title>Test sign-in</title><h1>Test sign-in</h1><p>Not Entra. Any address works; \
         one starting with \"admin\" is an admin.</p><form>{hidden}<label>Email <input name=\"email\" \
         type=\"email\" required></label> <button>Sign in</button></form>"
    ))
    .into_response()
}

/// With `login_hint` it signs in at once; otherwise it asks for an address.
async fn authorize(State(f): State<Arc<Fake>>, Query(q): Query<HashMap<String, String>>) -> Response {
    let get = |k: &str| q.get(k).cloned().unwrap_or_default();
    let Some(email) = q.get("email").or(q.get("login_hint")).cloned() else {
        return sign_in_page(&q);
    };
    if held(&f.users).get(&oid(&email)) == Some(&false) {
        return (StatusCode::FORBIDDEN, "This account is disabled.").into_response();
    }
    let (Ok(code), Ok(mut back)) = (yournotes::web::new_token(), url::Url::parse(&get("redirect_uri"))) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    held(&f.codes).insert(code.clone(), (email, get("nonce"), get("client_id")));
    back.query_pairs_mut().append_pair("code", &code).append_pair("state", &get("state"));
    Redirect::to(back.as_str()).into_response()
}

async fn token(State(f): State<Arc<Fake>>, Form(form): Form<HashMap<String, String>>) -> Response {
    if form.get("grant_type").map(String::as_str) == Some("client_credentials") {
        return Json(json!({"access_token": "fake-app-token"})).into_response();
    }
    let Some((email, nonce, client)) = form.get("code").and_then(|c| held(&f.codes).remove(c)) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let roles: &[&str] = if email.starts_with("admin") { &["admin"] } else { &[] };
    let claims = json!({"iss": f.internal, "aud": client, "exp": now + 600, "iat": now,
        "oid": oid(&email), "email": email, "nonce": nonce, "roles": roles});
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("test".into());
    let Ok(id_token) = jsonwebtoken::encode(&header, &claims, &f.key) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    Json(json!({"id_token": id_token})).into_response()
}

async fn create_user(State(f): State<Arc<Fake>>, Json(body): Json<Value>) -> Response {
    let id = oid(body["mail"].as_str().unwrap_or_default());
    let mut users = held(&f.users);
    if users.contains_key(&id) {
        return StatusCode::CONFLICT.into_response();
    }
    users.insert(id.clone(), true);
    (StatusCode::CREATED, Json(json!({"id": id}))).into_response()
}

async fn update_user(State(f): State<Arc<Fake>>, Path(id): Path<String>, Json(body): Json<Value>) -> StatusCode {
    held(&f.users).insert(id, body["accountEnabled"].as_bool().unwrap_or(true));
    StatusCode::NO_CONTENT
}

async fn delete_user(State(f): State<Arc<Fake>>, Path(id): Path<String>) -> StatusCode {
    held(&f.users).remove(&id);
    StatusCode::NO_CONTENT
}

const DIMENSIONS: usize = 128;
const COMMON: &[&str] = &[
    "the", "a", "an", "of", "in", "is", "are", "what", "how", "do", "does", "to", "and", "search", "query", "document",
    "it", "for", "on", "many",
];

fn words(text: &str) -> impl Iterator<Item = String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() > 1 && !COMMON.contains(w))
        .map(str::to_owned)
        .collect::<Vec<_>>()
        .into_iter()
}

/// Bag of hashed words: texts that share words are close.
async fn embeddings(Json(body): Json<Value>) -> Json<Value> {
    let inputs = body["input"].as_array().cloned().unwrap_or_default();
    // Markers like this one let a test reach a state that is otherwise hard to catch.
    if inputs.iter().any(|t| t.as_str().is_some_and(|t| t.contains("slow-embed"))) {
        tokio::time::sleep(std::time::Duration::from_secs(20)).await;
    }
    let data: Vec<Value> = inputs
        .iter()
        .enumerate()
        .map(|(index, text)| {
            let mut v = vec![0f32; DIMENSIONS];
            for word in words(text.as_str().unwrap_or_default()) {
                v[usize::from(Sha256::digest(word.as_bytes())[0]) % DIMENSIONS] += 1.0;
            }
            let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
            v.iter_mut().for_each(|x| *x /= norm);
            json!({"index": index, "embedding": v})
        })
        .collect();
    Json(json!({"data": data}))
}

/// Whether a model name that behaves like a reasoning model refuses the request.
fn reasoning_refuses(body: &Value) -> bool {
    let (has_max, has_temperature) = (body.get("max_tokens").is_some(), body.get("temperature").is_some());
    // Behaves like a reasoning model, which refuses these two settings.
    if body["model"] == "fake-reasoning" {
        return has_max || has_temperature;
    }
    // A reasoning model with a small context, which counts the reply allowance against it.
    if body["model"] == "fake-small-reasoning" {
        let words: usize = body["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["content"].as_str())
            .map(|c| c.len() / 4)
            .sum();
        return has_max || body["max_completion_tokens"].as_u64().is_some_and(|n| n as usize + words > 8192);
    }
    false
}

/// Replies to the special words a test puts in its question. None for an ordinary one.
async fn scripted(body: &Value, last: &str) -> Option<Response> {
    // Takes the usual settings, but thinks first: a small allowance is gone before it answers.
    let allowance = body["max_tokens"].as_u64().or(body["max_completion_tokens"].as_u64()).unwrap_or(0);
    if body["model"] == "fake-thinker" && allowance < 4000 {
        let thinking = json!({"choices": [{"message": {"content": ""}, "finish_reason": "length"}],
            "usage": {"total_tokens": allowance}});
        return Some(Json(thinking).into_response());
    }
    if last.contains("broken-reply") {
        return Some("this is not JSON".into_response());
    }
    if last.contains("slow-chat") {
        tokio::time::sleep(std::time::Duration::from_secs(4)).await;
    }
    let empty = json!({"choices": [{"message": {"content": null}}], "usage": {"total_tokens": 100}});
    last.contains("unreadable-reply").then(|| Json(empty).into_response())
}

/// The line, of all the passages, that shares the most words with the question.
fn best_line(passages: &[Value], question: &str) -> Option<(usize, Value, String)> {
    let wanted: Vec<String> = words(question).collect();
    let lines = |p: &Value| {
        let text = p["text"].as_str().unwrap_or_default().to_owned();
        let id = p["id"].clone();
        text.lines().map(|l| (id.clone(), l.trim().to_owned())).collect::<Vec<_>>()
    };
    passages
        .iter()
        .flat_map(lines)
        .filter(|(_, line)| line.len() >= 15)
        .map(|(id, line)| (words(&line).filter(|w| wanted.contains(w)).count(), id, line))
        .max_by_key(|(score, _, _)| *score)
}

fn draft_from(passages: &[Value], question: &str) -> Value {
    match best_line(passages, question) {
        Some((score, id, line)) if score > 0 => json!({"answerable": "full", "claims": [{"id": "c1", "text": line,
            "kind": "stated", "steps": [], "citations": [{"evidence": id, "quote": line}]}]}),
        _ => json!({"answerable": "none", "claims": []}),
    }
}

/// A quiz question per line of the passages, with the line itself as the right option.
fn quiz_from(passages: &[Value], count: usize) -> Value {
    let lines = passages.iter().flat_map(|p| {
        let text = p["text"].as_str().unwrap_or_default().to_owned();
        let id = p["id"].clone();
        text.lines().map(|l| (id.clone(), l.trim().to_owned())).collect::<Vec<_>>()
    });
    let questions = lines.filter(|(_, line)| line.len() >= 15 && !line.starts_with('#')).map(|(id, line)| {
        let about: Vec<String> = words(&line).take(4).collect();
        json!({"question": format!("What does your material say about {}?", about.join(" ")),
            "options": [line, "Something else entirely", "Nothing of the kind", "The opposite of that"],
            "correct": 0, "citations": [{"evidence": id, "quote": line}]})
    });
    json!({"questions": questions.take(count).collect::<Vec<_>>()})
}

/// Every option that a passage says word for word is correct.
fn quiz_verdicts(questions: &[Value], passages: &[Value]) -> Value {
    let said = |option: &Value| {
        let option = option.as_str().unwrap_or_default();
        passages.iter().any(|p| p["text"].as_str().unwrap_or_default().contains(option))
    };
    let one = |q: &Value| {
        let options = q["options"].as_array().cloned().unwrap_or_default();
        let correct: Vec<usize> = (0..options.len()).filter(|i| said(&options[*i])).collect();
        json!({"id": q["id"], "correct": correct, "supported": true})
    };
    json!({"verdicts": questions.iter().map(one).collect::<Vec<_>>()})
}

/// The two quiz prompts, told by their input.
fn quiz_reply(input: &Value) -> Option<Value> {
    let passages = input["passages"].as_array()?;
    if let Some(count) = input["count"].as_u64() {
        return Some(quiz_from(passages, count as usize));
    }
    input["questions"].as_array().map(|questions| quiz_verdicts(questions, passages))
}

fn reply_to(input: &Value) -> Value {
    if let Some(reply) = quiz_reply(input) {
        return reply;
    }
    if let Some(claims) = input["claims"].as_array() {
        let verdicts: Vec<_> = claims.iter().map(|c| json!({"id": c["id"], "supported": true})).collect();
        json!({"verdicts": verdicts})
    } else if input.get("failed_claims").is_some() {
        json!({"answerable": "full", "claims": []})
    } else if let Some(passages) = input["passages"].as_array() {
        let question = input["question"].as_str().unwrap_or_default();
        let pictured = question.contains("picture").then(|| pictured_draft(passages)).flatten();
        pictured.unwrap_or_else(|| draft_from(passages, question))
    } else {
        json!("OK")
    }
}

/// The model named `fake-locked` answers only to this key, so that a test sees the key arrive.
fn locked_out(headers: &HeaderMap, body: &Value) -> bool {
    let sent = headers.get("authorization").and_then(|value| value.to_str().ok());
    body["model"] == "fake-locked" && sent != Some("Bearer sk-test-key")
}

/// The text of the last message, and its pictures as their data URLs.
fn last_message(body: &Value) -> (String, Vec<String>) {
    let content = body["messages"].as_array().and_then(|m| m.last()).map(|m| &m["content"]);
    let Some(parts) = content.and_then(Value::as_array) else {
        return (content.and_then(Value::as_str).unwrap_or_default().to_owned(), vec![]);
    };
    let text = parts.first().and_then(|p| p["text"].as_str()).unwrap_or_default().to_owned();
    let pictures = parts.iter().filter_map(|p| p["image_url"]["url"].as_str().map(str::to_owned)).collect();
    (text, pictures)
}

/// Says what a picture holds. A test writes it into the file, after `yn-picture:`; a picture
/// without that, such as a rendered page, is read as a page about osmosis.
fn reading_of(pictures: &[String]) -> Value {
    let data = pictures.first().and_then(|url| url.split_once(',')).map(|(_, data)| data);
    let bytes = data.and_then(|data| STANDARD.decode(data).ok()).unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes);
    let marked = text.split_once("yn-picture:").and_then(|(_, rest)| rest.split_once(":end"));
    let (transcription, description) = match marked.and_then(|(said, _)| said.split_once('|')) {
        Some((transcription, description)) => (transcription, description),
        None => ("Osmosis moves water across a membrane.", "A diagram of a cell taking in water."),
    };
    json!({"transcription": transcription, "description": description})
}

/// A draft that cites what a picture shows: the first passage that is only its picture.
fn pictured_draft(passages: &[Value]) -> Option<Value> {
    let only = |p: &&Value| p["picture"] == "attached" && p["text"] == "";
    let id = passages.iter().find(only).map(|p| p["id"].clone())?;
    Some(json!({"answerable": "full", "claims": [{"id": "c1", "text": "The picture shows it.",
        "kind": "stated", "steps": [], "citations": [{"evidence": id, "quote": ""}]}]}))
}

/// The ways a model named for it fails, whatever it is asked.
async fn faulty(body: &Value) -> Option<Response> {
    // A provider may say that the key, the model or the balance is wrong without saying so.
    if body["model"] == "fake-broke" {
        return Some(Json(json!({"error": {"message": "insufficient balance"}})).into_response());
    }
    if body["model"] == "fake-slow" {
        tokio::time::sleep(std::time::Duration::from_secs(4)).await;
    }
    if body["model"] == "fake-garbled" {
        return Some("this is not JSON".into_response());
    }
    let refused = body["model"] == "fake-refuses" || reasoning_refuses(body);
    refused.then(|| StatusCode::BAD_REQUEST.into_response())
}

/// Recognises our prompts by their input. A draft quotes the line that shares the most words
/// with the question.
async fn chat(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if locked_out(&headers, &body) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if let Some(response) = faulty(&body).await {
        return response;
    }
    let (last, pictures) = last_message(&body);
    if let Some(response) = scripted(&body, &last).await {
        return response;
    }
    let input: Value = serde_json::from_str(&last).unwrap_or_default();
    let reply = if input["task"] == "read_picture" { reading_of(&pictures) } else { reply_to(&input) };
    // A picture that says this takes long to read.
    if reply["transcription"] == "slow-read" {
        tokio::time::sleep(std::time::Duration::from_secs(4)).await;
    }
    let content = reply.to_string();
    Json(json!({"choices": [{"message": {"content": content}, "finish_reason": "stop"}], "usage": {"total_tokens": 100}}))
        .into_response()
}

async fn set_page(State(f): State<Arc<Fake>>, Path(name): Path<String>, body: Bytes) -> StatusCode {
    held(&f.pages).insert(name, body);
    StatusCode::NO_CONTENT
}

/// A PDF by its name, and otherwise a web page, in the old Cyrillic set if the name says so. A name
/// with `slow` in it is slow to answer.
async fn page(State(f): State<Arc<Fake>>, Path(name): Path<String>) -> Response {
    if name.contains("slow") {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
    let said = match name.rsplit('.').next() {
        Some("pdf") => "application/pdf",
        Some("koi8") => "text/html; charset=koi8-r",
        _ => "text/html; charset=utf-8",
    };
    match held(&f.pages).get(&name) {
        Some(body) => ([(CONTENT_TYPE, said)], body.clone()).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn redirect(Query(q): Query<HashMap<String, String>>) -> Redirect {
    Redirect::temporary(q.get("to").map_or("/", String::as_str))
}

type Failure = Box<dyn std::error::Error>;

fn fake_provider() -> Result<Fake, Failure> {
    let private = rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048)?;
    let encode = |n: &rsa::BigUint| URL_SAFE_NO_PAD.encode(n.to_bytes_be());
    Ok(Fake {
        internal: yournotes::config::env_or("FAKE_URL", "http://fake:8080")?,
        public: yournotes::config::env_or("FAKE_PUBLIC_URL", "http://localhost:8090")?,
        key: EncodingKey::from_rsa_der(private.to_pkcs1_der()?.as_bytes()),
        jwk: json!({"kty": "RSA", "kid": "test", "alg": "RS256", "use": "sig",
            "n": encode(private.n()), "e": encode(private.e())}),
        codes: Mutex::default(),
        users: Mutex::default(),
        pages: Mutex::default(),
    })
}

#[tokio::main]
async fn main() -> Result<(), Failure> {
    yournotes::log::init("fake-provider");
    let router = Router::new()
        .route("/.well-known/openid-configuration", get(discovery))
        .route("/keys", get(keys))
        .route("/authorize", get(authorize))
        .route("/token", post(token))
        .route("/graph/users", post(create_user))
        .route("/graph/users/{id}", patch(update_user).delete(delete_user))
        .route("/v1/embeddings", post(embeddings))
        .route("/v1/chat/completions", post(chat))
        .route("/pages/{name}", get(page).put(set_page))
        .route("/redirect", get(redirect))
        .with_state(Arc::new(fake_provider()?));
    yournotes::web::serve(&yournotes::config::env_or("LISTEN", "0.0.0.0:8080")?, router).await?;
    Ok(())
}
