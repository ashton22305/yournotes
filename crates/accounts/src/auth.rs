//! Who you are: send the browser to Entra, check what comes back, start and end our session.

use crate::oidc::{Identity, IdentityProvider, Provider};
use crate::store::AuthStore;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{AppendHeaders, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::sync::Arc;
use yn_core::error::{Error, Result};
use yn_core::web::{SESSION_COOKIE, Session, cookie, new_token};

const LOGIN_COOKIE: &str = "__Host-login";

pub struct Auth<S = PgPool, P = Provider> {
    pub db: S,
    pub provider: P,
    /// The public origin, such as `https://localhost:8443`.
    pub origin: String,
    pub session_days: u32,
    /// How long the browser has to come back from the sign-in provider.
    pub signin_seconds: u64,
}

impl<S, P> Auth<S, P> {
    fn redirect_uri(&self) -> String {
        format!("{}/api/auth/callback", self.origin.trim_end_matches('/'))
    }
}

pub fn router<S, P>(state: Arc<Auth<S, P>>) -> Router
where
    S: AuthStore + 'static,
    P: IdentityProvider + 'static,
{
    Router::new()
        .route("/api/auth/login", get(login::<S, P>))
        .route("/api/auth/callback", get(callback::<S, P>))
        .route("/api/auth/me", get(me::<S, P>))
        .route("/api/auth/logout", post(logout::<S, P>))
        .with_state(state)
}

fn set_cookie(name: &str, value: &str, max_age: u64) -> String {
    format!("{name}={value}; Secure; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age}")
}

fn hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

async fn login<S: AuthStore, P: IdentityProvider>(State(app): State<Arc<Auth<S, P>>>) -> Result<Response> {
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

async fn account_for(db: &impl AuthStore, who: &Identity) -> Result<uuid::Uuid> {
    let (id, blocked) = db.upsert_account(&who.oid, &who.email).await?;
    if blocked {
        return Err(Error::forbidden("This account is disabled."));
    }
    Ok(id)
}

async fn callback<S: AuthStore, P: IdentityProvider>(
    State(app): State<Arc<Auth<S, P>>>,
    headers: HeaderMap,
    Query(q): Query<Returned>,
) -> Result<Response> {
    let (nonce, verifier) = remembered(&headers, q.state.as_deref())?;
    let code = q.code.ok_or_else(failed)?;
    let who = app.provider.redeem(&code, &app.redirect_uri(), &nonce, &verifier).await?;
    let id = account_for(&app.db, &who).await?;
    yn_core::log::set_account(id);
    let token = new_token()?;
    let seconds = session_seconds(app.session_days);
    app.db.insert_session(hash(&token), id, who.is_admin, seconds).await?;
    yn_core::log::info("signed_in", serde_json::json!({"account_id": id}));
    let cookies = [
        (header::SET_COOKIE, set_cookie(SESSION_COOKIE, &token, seconds)),
        (header::SET_COOKIE, set_cookie(LOGIN_COOKIE, "", 0)),
    ];
    Ok((AppendHeaders(cookies), Redirect::to("/")).into_response())
}

async fn me<S: AuthStore, P: IdentityProvider>(
    State(app): State<Arc<Auth<S, P>>>,
    Session(token): Session,
) -> Result<Json<serde_json::Value>> {
    let found = app.db.me(&token).await?.ok_or_else(Error::unauthenticated)?;
    yn_core::log::set_account(found.id);
    Ok(Json(serde_json::json!({"id": found.id, "email": found.email, "is_admin": found.is_admin})))
}

async fn logout<S: AuthStore, P: IdentityProvider>(
    State(app): State<Arc<Auth<S, P>>>,
    Session(token): Session,
) -> Result<Response> {
    app.db.delete_session(hash(&token)).await?;
    Ok((StatusCode::NO_CONTENT, AppendHeaders([(header::SET_COOKIE, set_cookie(SESSION_COOKIE, "", 0))]))
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Me;
    use crate::testing::{client, serve};
    use serde_json::{Value, json};
    use std::sync::{Mutex, MutexGuard};
    use uuid::Uuid;
    use yn_core::error::{Code, Dependency};

    #[derive(Clone)]
    struct Saved {
        hash: Vec<u8>,
        account: Uuid,
        is_admin: bool,
        seconds: u64,
    }

    #[derive(Default)]
    struct Records {
        /// Id, object id, email, disabled.
        accounts: Vec<(Uuid, String, String, bool)>,
        sessions: Vec<Saved>,
    }

    #[derive(Clone, Default)]
    struct FakeStore(Arc<Mutex<Records>>);

    impl FakeStore {
        fn records(&self) -> MutexGuard<'_, Records> {
            self.0.lock().unwrap()
        }
    }

    impl AuthStore for FakeStore {
        async fn upsert_account(&self, oid: &str, email: &str) -> Result<(Uuid, bool)> {
            let mut records = self.records();
            if let Some(found) = records.accounts.iter_mut().find(|a| a.1 == oid) {
                found.2 = email.into();
                return Ok((found.0, found.3));
            }
            let id = Uuid::new_v4();
            records.accounts.push((id, oid.into(), email.into(), false));
            Ok((id, false))
        }

        async fn insert_session(&self, hash: Vec<u8>, account: Uuid, is_admin: bool, seconds: u64) -> Result<()> {
            self.records().sessions.push(Saved { hash, account, is_admin, seconds });
            Ok(())
        }

        async fn me(&self, token: &str) -> Result<Option<Me>> {
            let records = self.records();
            let Some(session) = records.sessions.iter().find(|s| s.hash == hash(token)) else {
                return Ok(None);
            };
            let account = records.accounts.iter().find(|a| a.0 == session.account);
            Ok(account.map(|a| Me { id: a.0, email: a.2.clone(), is_admin: session.is_admin }))
        }

        async fn delete_session(&self, token_hash: Vec<u8>) -> Result<()> {
            self.records().sessions.retain(|s| s.hash != token_hash);
            Ok(())
        }
    }

    /// Signs in one person, or refuses, and notes what it was asked.
    #[derive(Clone, Default)]
    struct FakeProvider {
        refuses: bool,
        asked: Arc<Mutex<Vec<Vec<String>>>>,
    }

    impl IdentityProvider for FakeProvider {
        async fn authorize_url(&self, redirect: &str, state: &str, nonce: &str, verifier: &str) -> Result<String> {
            self.asked.lock().unwrap().push([redirect, state, nonce, verifier].map(str::to_owned).to_vec());
            Ok(format!("https://signin.example/?state={state}"))
        }

        async fn redeem(&self, code: &str, redirect: &str, nonce: &str, verifier: &str) -> Result<Identity> {
            self.asked.lock().unwrap().push([code, redirect, nonce, verifier].map(str::to_owned).to_vec());
            if self.refuses {
                return Err(Error::upstream(Dependency::SignIn, "Sign-in failed. Try again."));
            }
            Ok(Identity { oid: "o-1".into(), email: "ann@example.com".into(), is_admin: true })
        }
    }

    struct Service {
        url: String,
        store: FakeStore,
        provider: FakeProvider,
    }

    async fn service(provider: FakeProvider) -> Service {
        let store = FakeStore::default();
        let state = Auth {
            db: store.clone(),
            provider: provider.clone(),
            origin: "https://notes.example/".into(),
            session_days: 30,
            signin_seconds: 600,
        };
        Service { url: serve(router(Arc::new(state))).await, store, provider }
    }

    const REDIRECT: &str = "https://notes.example/api/auth/callback";
    const REMEMBERED: &str = "__Host-login=st.no.ve";

    fn cookies(response: &reqwest::Response) -> Vec<String> {
        let set = response.headers().get_all("set-cookie");
        set.iter().map(|v| v.to_str().unwrap().to_owned()).collect()
    }

    fn location(response: &reqwest::Response) -> &str {
        response.headers()["location"].to_str().unwrap()
    }

    async fn failure(response: reqwest::Response) -> (u16, Error) {
        (response.status().as_u16(), response.json().await.unwrap())
    }

    impl Service {
        async fn get(&self, path: &str, cookie: &str) -> reqwest::Response {
            client().get(format!("{}{path}", self.url)).header("cookie", cookie).send().await.unwrap()
        }

        /// Comes back from the provider, and returns the new session's token.
        async fn sign_in(&self) -> String {
            let response = self.get("/api/auth/callback?code=c&state=st", REMEMBERED).await;
            let cookie = cookies(&response).remove(0);
            cookie.strip_prefix("__Host-session=").unwrap().split(';').next().unwrap().to_owned()
        }

        async fn log_out(&self, token: &str) -> reqwest::Response {
            let request = client().post(format!("{}/api/auth/logout", self.url));
            request.header("cookie", format!("__Host-session={token}")).send().await.unwrap()
        }
    }

    #[tokio::test]
    async fn login_sends_the_browser_to_the_provider_and_remembers_what_it_sent() {
        let s = service(FakeProvider::default()).await;
        let response = s.get("/api/auth/login", "").await;
        assert_eq!(response.status(), 303);
        let asked = s.provider.asked.lock().unwrap()[0].clone();
        let [redirect, state, nonce, verifier] = asked.try_into().unwrap();
        assert_eq!(redirect, REDIRECT);
        assert!(state != nonce && nonce != verifier && state != verifier && state.len() == 64);
        assert_eq!(location(&response), format!("https://signin.example/?state={state}"));
        let expected =
            format!("__Host-login={state}.{nonce}.{verifier}; Secure; HttpOnly; SameSite=Lax; Path=/; Max-Age=600");
        assert_eq!(cookies(&response), [expected]);
    }

    #[tokio::test]
    async fn coming_back_saves_a_hashed_session_and_sets_its_cookie() {
        let s = service(FakeProvider::default()).await;
        let response = s.get("/api/auth/callback?code=c-1&state=st", REMEMBERED).await;
        assert_eq!((response.status().as_u16(), location(&response)), (303, "/"));
        assert_eq!(s.provider.asked.lock().unwrap()[0], ["c-1", REDIRECT, "no", "ve"]);
        let session = s.store.records().sessions[0].clone();
        assert_eq!((session.is_admin, session.seconds), (true, 2_592_000));
        assert_eq!(session.account, s.store.records().accounts[0].0);
        let set = cookies(&response);
        let token = set[0].strip_prefix("__Host-session=").unwrap().split(';').next().unwrap();
        assert_eq!(session.hash, Sha256::digest(token.as_bytes()).to_vec());
        assert_eq!(set[0], format!("__Host-session={token}; Secure; HttpOnly; SameSite=Lax; Path=/; Max-Age=2592000"));
        assert_eq!(set[1], "__Host-login=; Secure; HttpOnly; SameSite=Lax; Path=/; Max-Age=0");
    }

    #[tokio::test]
    async fn a_return_that_does_not_match_what_was_remembered_is_forbidden_and_saves_nothing() {
        let s = service(FakeProvider::default()).await;
        let returns = [
            ("code=c&state=st", ""),
            ("code=c&state=st", "__Host-login=st.no"),
            ("code=c&state=other", REMEMBERED),
            ("code=c", REMEMBERED),
            ("state=st", REMEMBERED),
        ];
        for (query, cookie) in returns {
            let (status, error) = failure(s.get(&format!("/api/auth/callback?{query}"), cookie).await).await;
            assert_eq!((status, error.code), (403, Code::Forbidden), "{query} {cookie}");
            assert_eq!(error.message, "Sign-in failed. Go back and try again.");
        }
        assert!(s.provider.asked.lock().unwrap().is_empty(), "the code was never redeemed");
        assert!(s.store.records().accounts.is_empty() && s.store.records().sessions.is_empty());
    }

    #[tokio::test]
    async fn a_refused_code_makes_no_account_or_session() {
        let s = service(FakeProvider { refuses: true, ..Default::default() }).await;
        let (status, error) = failure(s.get("/api/auth/callback?code=c&state=st", REMEMBERED).await).await;
        assert_eq!((status, error.code), (502, Code::Upstream));
        assert!(s.store.records().accounts.is_empty() && s.store.records().sessions.is_empty());
    }

    #[tokio::test]
    async fn a_disabled_account_gets_no_session() {
        let s = service(FakeProvider::default()).await;
        s.store.records().accounts.push((Uuid::new_v4(), "o-1".into(), "old@example.com".into(), true));
        let response = s.get("/api/auth/callback?code=c&state=st", REMEMBERED).await;
        assert!(cookies(&response).is_empty());
        let (status, error) = failure(response).await;
        assert_eq!((status, error.message.as_str()), (403, "This account is disabled."));
        assert!(s.store.records().sessions.is_empty());
    }

    #[tokio::test]
    async fn me_says_who_the_session_belongs_to() {
        let s = service(FakeProvider::default()).await;
        let token = s.sign_in().await;
        let response = s.get("/api/auth/me", &format!("__Host-session={token}")).await;
        let id = s.store.records().accounts[0].0;
        let expected = json!({"id": id, "email": "ann@example.com", "is_admin": true});
        assert_eq!(response.json::<Value>().await.unwrap(), expected);
        for cookie in ["", "__Host-session=unknown"] {
            let (status, error) = failure(s.get("/api/auth/me", cookie).await).await;
            assert_eq!((status, error.code), (401, Code::Unauthenticated), "{cookie}");
        }
    }

    #[tokio::test]
    async fn logging_out_ends_that_session_only() {
        let s = service(FakeProvider::default()).await;
        let (one, two) = (s.sign_in().await, s.sign_in().await);
        let response = s.log_out(&one).await;
        assert_eq!(response.status(), 204);
        assert_eq!(cookies(&response), ["__Host-session=; Secure; HttpOnly; SameSite=Lax; Path=/; Max-Age=0"]);
        let left: Vec<_> = s.store.records().sessions.iter().map(|s| s.hash.clone()).collect();
        assert_eq!(left, [hash(&two)]);
    }
}
