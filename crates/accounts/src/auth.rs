//! Who you are: send the browser to Entra, check what comes back, start and end our session.

use crate::oidc::{Identity, Provider};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{AppendHeaders, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::sync::Arc;
use yn_core::db;
use yn_core::error::{Error, Result};
use yn_core::web::{SESSION_COOKIE, Session, cookie, new_token};

const LOGIN_COOKIE: &str = "__Host-login";

pub struct Auth {
    pub db: PgPool,
    pub provider: Provider,
    /// The public origin, such as `https://localhost:8443`.
    pub origin: String,
    pub session_days: u32,
    /// How long the browser has to come back from the sign-in provider.
    pub signin_seconds: u64,
}

impl Auth {
    fn redirect_uri(&self) -> String {
        format!("{}/api/auth/callback", self.origin.trim_end_matches('/'))
    }
}

pub fn router(state: Arc<Auth>) -> Router {
    Router::new()
        .route("/api/auth/login", get(login))
        .route("/api/auth/callback", get(callback))
        .route("/api/auth/me", get(me))
        .route("/api/auth/logout", post(logout))
        .with_state(state)
}

fn set_cookie(name: &str, value: &str, max_age: u64) -> String {
    format!("{name}={value}; Secure; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age}")
}

fn hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

async fn login(State(app): State<Arc<Auth>>) -> Result<Response> {
    let (state, nonce, verifier) = (new_token()?, new_token()?, new_token()?);
    let url = app.provider.authorize_url(&app.redirect_uri(), &state, &nonce, &verifier).await?;
    let remember = set_cookie(LOGIN_COOKIE, &format!("{state}.{nonce}.{verifier}"), app.signin_seconds);
    Ok((AppendHeaders([(header::SET_COOKIE, remember)]), Redirect::to(&url)).into_response())
}

#[derive(Deserialize)]
struct Returned {
    code: Option<String>,
    state: Option<String>,
}

fn session_seconds(days: u32) -> u64 {
    u64::from(days) * 86_400
}

fn failed() -> Error {
    Error::forbidden("Sign-in failed. Go back and try again.")
}

/// The nonce and verifier remembered at login, once the state that came back is the one sent.
fn remembered(headers: &HeaderMap, returned: Option<&str>) -> Result<(String, String)> {
    let saved = cookie(headers, LOGIN_COOKIE).ok_or_else(failed)?;
    let mut parts = saved.split('.');
    let (Some(state), Some(nonce), Some(verifier)) = (parts.next(), parts.next(), parts.next()) else {
        return Err(failed());
    };
    if returned != Some(state) {
        return Err(failed());
    }
    Ok((nonce.to_owned(), verifier.to_owned()))
}

/// The first sign-in creates the local record. A disabled or deleted account gets no session at all.
const UPSERT_ACCOUNT: &str = "INSERT INTO account (entra_oid, email) VALUES ($1, $2)
    ON CONFLICT (entra_oid) DO UPDATE SET email = excluded.email
    RETURNING id, blocked_at IS NOT NULL OR deleted_at IS NOT NULL";

async fn account_for(db: &PgPool, who: &Identity) -> Result<uuid::Uuid> {
    let found = sqlx::query_as(UPSERT_ACCOUNT).bind(&who.oid).bind(&who.email).fetch_one(db).await?;
    let (id, blocked): (uuid::Uuid, bool) = found;
    if blocked {
        return Err(Error::forbidden("This account is disabled."));
    }
    Ok(id)
}

const INSERT_SESSION: &str = "INSERT INTO session (token_hash, account_id, is_admin, expires_at)
    VALUES ($1, $2, $3, now() + make_interval(secs => $4))";

async fn start_session(db: &PgPool, id: uuid::Uuid, is_admin: bool, token: &str, seconds: u64) -> Result<()> {
    let query = sqlx::query(INSERT_SESSION).bind(hash(token)).bind(id).bind(is_admin).bind(seconds as f64);
    query.execute(db).await?;
    Ok(())
}

async fn callback(State(app): State<Arc<Auth>>, headers: HeaderMap, Query(q): Query<Returned>) -> Result<Response> {
    let (nonce, verifier) = remembered(&headers, q.state.as_deref())?;
    let code = q.code.ok_or_else(failed)?;
    let who = app.provider.redeem(&code, &app.redirect_uri(), &nonce, &verifier).await?;
    let id = account_for(&app.db, &who).await?;
    yn_core::log::set_account(id);
    let token = new_token()?;
    let seconds = session_seconds(app.session_days);
    start_session(&app.db, id, who.is_admin, &token, seconds).await?;
    yn_core::log::info("signed_in", serde_json::json!({"account_id": id}));
    let cookies = [
        (header::SET_COOKIE, set_cookie(SESSION_COOKIE, &token, seconds)),
        (header::SET_COOKIE, set_cookie(LOGIN_COOKIE, "", 0)),
    ];
    Ok((AppendHeaders(cookies), Redirect::to("/")).into_response())
}

async fn me(State(app): State<Arc<Auth>>, Session(token): Session) -> Result<Json<serde_json::Value>> {
    let mut tx = db::as_session(&app.db, &token).await?;
    let found: Option<(uuid::Uuid, String, bool)> = sqlx::query_as(
        "SELECT a.id, a.email, s.is_admin
         FROM live_session() s JOIN account a ON a.id = s.account_id",
    )
    .fetch_optional(&mut *tx)
    .await?;
    let (id, email, is_admin) = found.ok_or_else(Error::unauthenticated)?;
    yn_core::log::set_account(id);
    Ok(Json(serde_json::json!({"id": id, "email": email, "is_admin": is_admin})))
}

async fn logout(State(app): State<Arc<Auth>>, Session(token): Session) -> Result<Response> {
    sqlx::query("DELETE FROM session WHERE token_hash = $1").bind(hash(&token)).execute(&app.db).await?;
    Ok((StatusCode::NO_CONTENT, AppendHeaders([(header::SET_COOKIE, set_cookie(SESSION_COOKIE, "", 0))]))
        .into_response())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_failed_sign_in_is_forbidden_and_says_nothing_of_why() {
        let e = super::failed();
        assert_eq!(e.code, yn_core::error::Code::Forbidden);
        assert_eq!(e.message, "Sign-in failed. Go back and try again.");
    }

    #[test]
    fn a_session_lasts_whole_days() {
        assert_eq!(super::session_seconds(30), 2_592_000);
    }
}
