//! Stands in for Entra (sign-in and account management), a chat model and an embedding API in
//! tests. Only built with the `testkit` feature. It trusts anyone who types an email address.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "a test fixture that never ships in a release image")]

use axum::extract::{Form, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use rsa::pkcs1::EncodeRsaPrivateKey;
use rsa::traits::PublicKeyParts;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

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

/// With `login_hint` it signs in at once; otherwise it asks for an address.
async fn authorize(State(f): State<Arc<Fake>>, Query(q): Query<HashMap<String, String>>) -> Response {
    let get = |k: &str| q.get(k).cloned().unwrap_or_default();
    let email = q.get("email").or(q.get("login_hint")).cloned();
    let Some(email) = email else {
        let hidden: String = q
            .iter()
            .map(|(k, v)| format!("<input type=\"hidden\" name=\"{}\" value=\"{}\">", escape(k), escape(v)))
            .collect();
        return Html(format!(
            "<!doctype html><title>Test sign-in</title><h1>Test sign-in</h1><p>Not Entra. Any address works; \
             one starting with \"admin\" is an admin.</p><form>{hidden}<label>Email <input name=\"email\" \
             type=\"email\" required></label> <button>Sign in</button></form>"
        ))
        .into_response();
    };
    if f.users.lock().unwrap().get(&oid(&email)) == Some(&false) {
        return (StatusCode::FORBIDDEN, "This account is disabled.").into_response();
    }
    let code = yournotes::web::new_token();
    f.codes.lock().unwrap().insert(code.clone(), (email, get("nonce"), get("client_id")));
    let mut back = url::Url::parse(&get("redirect_uri")).expect("a redirect URI");
    back.query_pairs_mut().append_pair("code", &code).append_pair("state", &get("state"));
    Redirect::to(back.as_str()).into_response()
}

async fn token(State(f): State<Arc<Fake>>, Form(form): Form<HashMap<String, String>>) -> Response {
    if form.get("grant_type").map(String::as_str) == Some("client_credentials") {
        return Json(json!({"access_token": "fake-app-token"})).into_response();
    }
    let Some((email, nonce, client)) = form.get("code").and_then(|c| f.codes.lock().unwrap().remove(c)) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let roles: &[&str] = if email.starts_with("admin") { &["admin"] } else { &[] };
    let claims = json!({"iss": f.internal, "aud": client, "exp": now + 600, "iat": now,
        "oid": oid(&email), "email": email, "nonce": nonce, "roles": roles});
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("test".into());
    let id_token = jsonwebtoken::encode(&header, &claims, &f.key).expect("signs");
    Json(json!({"id_token": id_token})).into_response()
}

async fn create_user(State(f): State<Arc<Fake>>, Json(body): Json<Value>) -> Response {
    let id = oid(body["mail"].as_str().unwrap_or_default());
    let mut users = f.users.lock().unwrap();
    if users.contains_key(&id) {
        return StatusCode::CONFLICT.into_response();
    }
    users.insert(id.clone(), true);
    (StatusCode::CREATED, Json(json!({"id": id}))).into_response()
}

async fn update_user(State(f): State<Arc<Fake>>, Path(id): Path<String>, Json(body): Json<Value>) -> StatusCode {
    f.users.lock().unwrap().insert(id, body["accountEnabled"].as_bool().unwrap_or(true));
    StatusCode::NO_CONTENT
}

async fn delete_user(State(f): State<Arc<Fake>>, Path(id): Path<String>) -> StatusCode {
    f.users.lock().unwrap().remove(&id);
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

/// Recognises our prompts by their input. A draft quotes the line that shares the most words
/// with the question.
async fn chat(Json(body): Json<Value>) -> Response {
    // Behaves like a reasoning model, which refuses these two settings.
    if body["model"] == "fake-reasoning" && (body.get("max_tokens").is_some() || body.get("temperature").is_some()) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    // A reasoning model with a small context, which counts the reply allowance against it.
    if body["model"] == "fake-small-reasoning" {
        let prompt: usize = body["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["content"].as_str())
            .map(|c| c.len() / 4)
            .sum();
        let too_big = body["max_completion_tokens"].as_u64().is_some_and(|n| n as usize + prompt > 8192);
        if body.get("max_tokens").is_some() || too_big {
            return StatusCode::BAD_REQUEST.into_response();
        }
    }
    // Takes the usual settings, but thinks first: a small allowance is gone before it answers.
    let allowance = body["max_tokens"].as_u64().or(body["max_completion_tokens"].as_u64()).unwrap_or(0);
    if body["model"] == "fake-thinker" && allowance < 4000 {
        return Json(json!({"choices": [{"message": {"content": ""}, "finish_reason": "length"}],
            "usage": {"total_tokens": allowance}}))
        .into_response();
    }
    let last =
        body["messages"].as_array().and_then(|m| m.last()).and_then(|m| m["content"].as_str()).unwrap_or_default();
    if last.contains("broken-reply") {
        return "this is not JSON".into_response();
    }
    if last.contains("slow-chat") {
        tokio::time::sleep(std::time::Duration::from_secs(4)).await;
    }
    if last.contains("unreadable-reply") {
        return Json(json!({"choices": [{"message": {"content": null}}], "usage": {"total_tokens": 100}}))
            .into_response();
    }
    let input: Value = serde_json::from_str(last).unwrap_or_default();
    let reply = if let Some(claims) = input["claims"].as_array() {
        let verdicts: Vec<_> = claims.iter().map(|c| json!({"id": c["id"], "supported": true})).collect();
        json!({"verdicts": verdicts})
    } else if input.get("failed_claims").is_some() {
        json!({"answerable": "full", "claims": []})
    } else if let Some(passages) = input["passages"].as_array() {
        let wanted: Vec<String> = words(input["question"].as_str().unwrap_or_default()).collect();
        let best = passages
            .iter()
            .flat_map(|p| {
                p["text"].as_str().unwrap_or_default().lines().map(move |l| (p["id"].clone(), l.trim().to_owned()))
            })
            .filter(|(_, line)| line.len() >= 15)
            .map(|(id, line)| (words(&line).filter(|w| wanted.contains(w)).count(), id, line))
            .max_by_key(|(score, _, _)| *score);
        match best {
            Some((score, id, line)) if score > 0 => json!({"answerable": "full", "claims": [{"id": "c1", "text": line,
                "kind": "stated", "steps": [], "citations": [{"evidence": id, "quote": line}]}]}),
            _ => json!({"answerable": "none", "claims": []}),
        }
    } else {
        json!("OK")
    };
    Json(json!({"choices": [{"message": {"content": reply.to_string()}, "finish_reason": "stop"}], "usage": {"total_tokens": 100}})).into_response()
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    yournotes::log::init("fake-provider");
    let internal = yournotes::config::env_or("FAKE_URL", "http://fake:8080");
    let public = yournotes::config::env_or("FAKE_PUBLIC_URL", "http://localhost:8090");
    let private = rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048)?;
    let encode = |n: &rsa::BigUint| URL_SAFE_NO_PAD.encode(n.to_bytes_be());
    let fake = Arc::new(Fake {
        internal,
        public,
        key: EncodingKey::from_rsa_der(private.to_pkcs1_der()?.as_bytes()),
        jwk: json!({"kty": "RSA", "kid": "test", "alg": "RS256", "use": "sig",
            "n": encode(private.n()), "e": encode(private.e())}),
        codes: Mutex::default(),
        users: Mutex::default(),
    });
    let router = Router::new()
        .route("/.well-known/openid-configuration", get(discovery))
        .route("/keys", get(keys))
        .route("/authorize", get(authorize))
        .route("/token", post(token))
        .route("/graph/users", post(create_user))
        .route("/graph/users/{id}", patch(update_user).delete(delete_user))
        .route("/v1/embeddings", post(embeddings))
        .route("/v1/chat/completions", post(chat))
        .with_state(fake);
    yournotes::web::serve(&yournotes::config::env_or("LISTEN", "0.0.0.0:8080"), router).await?;
    Ok(())
}
