//! Just enough OpenID Connect and Microsoft Graph for Entra External ID. Tests point the same
//! code at the fake provider.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, jwk::JwkSet};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use url::Url;
use yn_core::error::{Dependency, Error, Result};

#[derive(Clone, Deserialize)]
pub struct Discovery {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub jwks_uri: String,
}

pub struct Provider {
    http: reqwest::Client,
    discovery_url: String,
    pub client_id: String,
    client_secret: String,
    found: tokio::sync::OnceCell<Discovery>,
}

pub struct Identity {
    /// Entra's object id: the account key.
    pub oid: String,
    pub email: String,
    pub is_admin: bool,
}

fn down() -> Error {
    Error::unavailable(Dependency::SignIn)
}

fn refused() -> Error {
    Error::upstream(Dependency::SignIn, "Sign-in failed. Try again.")
}

#[derive(Deserialize)]
struct Claims {
    oid: Option<String>,
    email: Option<String>,
    preferred_username: Option<String>,
    nonce: Option<String>,
    #[serde(default)]
    roles: Vec<String>,
}

fn decode_claims(token: &str, keys: &JwkSet, issuer: &str, client_id: &str) -> Result<Claims> {
    let header = jsonwebtoken::decode_header(token).map_err(|_| refused())?;
    let jwk = header.kid.as_deref().and_then(|kid| keys.find(kid)).ok_or_else(refused)?;
    let key = DecodingKey::from_jwk(jwk).map_err(|_| refused())?;
    let mut rules = Validation::new(Algorithm::RS256);
    rules.set_audience(&[client_id]);
    rules.set_issuer(&[issuer]);
    rules.set_required_spec_claims(&["exp", "aud", "iss"]);
    Ok(jsonwebtoken::decode::<Claims>(token, &key, &rules).map_err(|_| refused())?.claims)
}

/// Checks an ID token: signature against the provider's keys, issuer, audience, expiry and the
/// nonce of this sign-in. Anything else is refused.
pub fn check_id_token(token: &str, keys: &JwkSet, issuer: &str, client_id: &str, nonce: &str) -> Result<Identity> {
    let claims = decode_claims(token, keys, issuer, client_id)?;
    if claims.nonce.as_deref() != Some(nonce) {
        return Err(refused());
    }
    Ok(Identity {
        oid: claims.oid.ok_or_else(refused)?,
        email: claims.email.or(claims.preferred_username).ok_or_else(refused)?,
        is_admin: claims.roles.iter().any(|r| r == "admin"),
    })
}

/// What the auth service asks of the identity provider.
pub trait IdentityProvider: Send + Sync {
    /// Where to send the browser to sign in.
    fn authorize_url(
        &self,
        redirect: &str,
        state: &str,
        nonce: &str,
        verifier: &str,
    ) -> impl Future<Output = Result<String>> + Send;

    /// Exchanges the code and checks the ID token: signature, issuer, audience, expiry and nonce.
    fn redeem(
        &self,
        code: &str,
        redirect: &str,
        nonce: &str,
        verifier: &str,
    ) -> impl Future<Output = Result<Identity>> + Send;
}

impl IdentityProvider for Provider {
    async fn authorize_url(&self, redirect: &str, state: &str, nonce: &str, verifier: &str) -> Result<String> {
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let mut url = Url::parse(&self.discovery().await?.authorization_endpoint).map_err(Error::internal)?;
        url.query_pairs_mut()
            .append_pair("client_id", &self.client_id)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", redirect)
            .append_pair("scope", "openid profile email")
            .append_pair("state", state)
            .append_pair("nonce", nonce)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        Ok(url.into())
    }

    async fn redeem(&self, code: &str, redirect: &str, nonce: &str, verifier: &str) -> Result<Identity> {
        let discovery = self.discovery().await?;
        let form = [
            ("grant_type", "authorization_code"),
            ("client_id", &self.client_id),
            ("client_secret", &self.client_secret),
            ("code", code),
            ("redirect_uri", redirect),
            ("code_verifier", verifier),
        ];
        let response = self.token_call(&form).await?;
        if !response.status().is_success() {
            return Err(refused());
        }
        let tokens: Tokens = response.json().await.map_err(|_| refused())?;
        let keys = self.http.get(&discovery.jwks_uri).send().await.map_err(|_| down())?;
        let keys: JwkSet = keys.json().await.map_err(|_| down())?;
        check_id_token(&tokens.id_token, &keys, &discovery.issuer, &self.client_id, nonce)
    }
}

impl Provider {
    /// `authority` is the issuer base, such as `https://<tenant>.ciamlogin.com/<tenant-id>/v2.0`.
    pub fn new(authority: &str, client_id: &str, client_secret: &str, call_seconds: u64) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(call_seconds))
            .build()
            .map_err(|e| Error::internal(format!("an HTTP client: {e}")))?;
        Ok(Self {
            http,
            discovery_url: format!("{}/.well-known/openid-configuration", authority.trim_end_matches('/')),
            client_id: client_id.into(),
            client_secret: client_secret.into(),
            found: Default::default(),
        })
    }

    pub async fn discovery(&self) -> Result<&Discovery> {
        self.found
            .get_or_try_init(|| async {
                let r = self.http.get(&self.discovery_url).send().await.map_err(|_| down())?;
                r.json().await.map_err(|_| down())
            })
            .await
    }

    async fn token_call(&self, form: &[(&str, &str)]) -> Result<reqwest::Response> {
        let endpoint = &self.discovery().await?.token_endpoint;
        self.http.post(endpoint).form(form).send().await.map_err(|_| down())
    }

    async fn app_token(&self, scope: &str) -> Result<String> {
        let form = [
            ("grant_type", "client_credentials"),
            ("client_id", &self.client_id),
            ("client_secret", &self.client_secret),
            ("scope", scope),
        ];
        let response = self.token_call(&form).await?;
        if !response.status().is_success() {
            return Err(down());
        }
        Ok(response.json::<AppToken>().await.map_err(|_| down())?.access_token)
    }
}

#[derive(Deserialize)]
struct Tokens {
    id_token: String,
}

#[derive(Deserialize)]
struct AppToken {
    access_token: String,
}

#[derive(Deserialize)]
struct Created {
    id: String,
}

/// What the admin service asks of Entra's directory, through Microsoft Graph.
pub trait UserDirectory: Send + Sync {
    /// Returns the new account's object id.
    fn create(&self, email: &str, password: &str) -> impl Future<Output = Result<String>> + Send;

    fn set_enabled(&self, oid: &str, enabled: bool) -> impl Future<Output = Result<()>> + Send;

    /// Already gone counts as done.
    fn delete(&self, oid: &str) -> impl Future<Output = Result<()>> + Send;
}

/// Account management in Entra. Only the admin service holds credentials that allow it.
pub struct Directory {
    pub provider: Provider,
    /// `https://graph.microsoft.com/v1.0`
    pub graph: String,
    /// `<tenant>.onmicrosoft.com`
    pub tenant_domain: String,
}

impl Directory {
    async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<reqwest::Response> {
        let token = self.provider.app_token("https://graph.microsoft.com/.default").await?;
        let mut request = self
            .provider
            .http
            .request(method, format!("{}{path}", self.graph.trim_end_matches('/')))
            .bearer_auth(token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.map_err(|_| down())?;
        if response.status().is_server_error() {
            return Err(down());
        }
        // Too many calls: as unavailable as a failing server.
        if response.status().as_u16() == 429 {
            return Err(down());
        }
        Ok(response)
    }
}

impl UserDirectory for Directory {
    async fn create(&self, email: &str, password: &str) -> Result<String> {
        let body = new_user(email, password, &self.tenant_domain);
        let response = self.call(reqwest::Method::POST, "/users", Some(body)).await?;
        let status = response.status().as_u16();
        if status == 400 || status == 409 {
            return Err(Error::conflict(
                "The sign-in provider wouldn't create that account. Check the address isn't already in use.",
            ));
        }
        if !response.status().is_success() {
            return Err(down());
        }
        Ok(response.json::<Created>().await.map_err(|_| down())?.id)
    }

    async fn set_enabled(&self, oid: &str, enabled: bool) -> Result<()> {
        let body = serde_json::json!({"accountEnabled": enabled});
        let response = self.call(reqwest::Method::PATCH, &format!("/users/{}", segment(oid)?), Some(body)).await?;
        response.status().is_success().then_some(()).ok_or_else(down)
    }

    async fn delete(&self, oid: &str) -> Result<()> {
        let response = self.call(reqwest::Method::DELETE, &format!("/users/{}", segment(oid)?), None).await?;
        (response.status().is_success() || response.status().as_u16() == 404).then_some(()).ok_or_else(down)
    }
}

fn new_user(email: &str, password: &str, tenant_domain: &str) -> serde_json::Value {
    serde_json::json!({
        "accountEnabled": true,
        "displayName": email,
        "mail": email,
        "identities": [{"signInType": "emailAddress", "issuer": tenant_domain, "issuerAssignedId": email}],
        "passwordProfile": {"password": password, "forceChangePasswordNextSignIn": true},
        "passwordPolicies": "DisablePasswordExpiration",
    })
}

/// An object id goes into a path, so it must be nothing but an id.
fn segment(oid: &str) -> Result<&str> {
    let ok = !oid.is_empty() && oid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    ok.then_some(oid).ok_or_else(|| Error::internal("bad object id"))
}

#[cfg(test)]
#[cfg(feature = "testkit")]
pub(super) mod tests {
    use super::*;
    use jsonwebtoken::{EncodingKey, Header};
    use rsa::pkcs1::EncodeRsaPrivateKey;
    use rsa::traits::PublicKeyParts;
    use serde_json::{Value, json};
    use std::sync::OnceLock;

    pub(super) const ISSUER: &str = "https://issuer.example/v2.0";
    pub(super) const CLIENT: &str = "client-1";
    pub(super) const NONCE: &str = "nonce-1";

    pub(super) struct Key {
        encoding: EncodingKey,
        pub(super) jwk: Value,
    }

    fn key(kid: &str) -> Key {
        let private = rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048).unwrap();
        let encode = |n: &rsa::BigUint| URL_SAFE_NO_PAD.encode(n.to_bytes_be());
        Key {
            encoding: EncodingKey::from_rsa_der(private.to_pkcs1_der().unwrap().as_bytes()),
            jwk: json!({"kty": "RSA", "kid": kid, "alg": "RS256", "use": "sig",
                "n": encode(private.n()), "e": encode(private.e())}),
        }
    }

    /// The provider's key, and some other party's key with the same key id.
    pub(super) fn keys() -> &'static (Key, Key) {
        static KEYS: OnceLock<(Key, Key)> = OnceLock::new();
        KEYS.get_or_init(|| (key("k"), key("k")))
    }

    fn published() -> JwkSet {
        serde_json::from_value(json!({"keys": [keys().0.jwk]})).unwrap()
    }

    fn now() -> i64 {
        time::OffsetDateTime::now_utc().unix_timestamp()
    }

    pub(super) fn claims() -> Value {
        json!({"iss": ISSUER, "aud": CLIENT, "exp": now() + 600, "oid": "o-1", "email": "a@example.com",
            "nonce": NONCE, "roles": []})
    }

    pub(super) fn sign(claims: &Value, signer: &Key, kid: &str) -> String {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(kid.into());
        jsonwebtoken::encode(&header, claims, &signer.encoding).unwrap()
    }

    fn check(token: &str) -> Result<Identity> {
        check_id_token(token, &published(), ISSUER, CLIENT, NONCE)
    }

    #[test]
    fn a_good_token_is_accepted() {
        let who = check(&sign(&claims(), &keys().0, "k")).unwrap();
        assert_eq!((who.oid.as_str(), who.email.as_str(), who.is_admin), ("o-1", "a@example.com", false));
        let mut admin = claims();
        admin["roles"] = json!(["admin"]);
        assert!(check(&sign(&admin, &keys().0, "k")).unwrap().is_admin);
    }

    fn with_claim(field: &str, value: Value) -> String {
        let mut c = claims();
        c[field] = value;
        sign(&c, &keys().0, "k")
    }

    fn without_oid() -> String {
        let mut c = claims();
        c.as_object_mut().unwrap().remove("oid");
        sign(&c, &keys().0, "k")
    }

    #[test]
    fn a_forged_or_misdirected_token_is_refused() {
        let tokens = [
            ("wrong issuer", with_claim("iss", json!("https://evil.example/v2.0"))),
            ("wrong audience", with_claim("aud", json!("someone-else"))),
            ("expired", with_claim("exp", json!(now() - 3600))),
            ("wrong nonce", with_claim("nonce", json!("another-sign-in"))),
            ("no nonce", with_claim("nonce", Value::Null)),
            ("no object id", without_oid()),
            ("signed by another key", sign(&claims(), &keys().1, "k")),
            ("unknown key id", sign(&claims(), &keys().0, "other")),
            ("not a token", "abc.def.ghi".to_owned()),
        ];
        for (what, token) in tokens {
            assert!(check(&token).is_err(), "{what} was accepted");
        }
    }

    #[test]
    fn a_token_cannot_be_made_with_the_public_key_or_no_signature() {
        // HS256 signed with a secret anyone could know.
        let mut header = Header::new(Algorithm::HS256);
        header.kid = Some("k".into());
        let hs = jsonwebtoken::encode(&header, &claims(), &EncodingKey::from_secret(b"public").unwrap()).unwrap();
        assert!(check(&hs).is_err(), "HS256");
        // alg none: header and claims, no signature.
        let part = |v: Value| URL_SAFE_NO_PAD.encode(v.to_string());
        let none = format!("{}.{}.", part(json!({"alg": "none", "kid": "k"})), part(claims()));
        assert!(check(&none).is_err(), "no signature");
    }

    #[test]
    fn a_token_for_an_earlier_sign_in_cannot_be_replayed_into_a_new_one() {
        let earlier = sign(&claims(), &keys().0, "k");
        assert!(check_id_token(&earlier, &published(), ISSUER, CLIENT, "a-new-sign-in").is_err());
    }
}

#[cfg(test)]
mod failures {
    use super::*;
    use yn_core::error::Code;

    #[test]
    fn an_identity_provider_that_cannot_be_reached_is_unavailable_and_one_that_misbehaves_is_an_upstream_failure() {
        assert_eq!(down().code, Code::Unavailable);
        assert_eq!(refused().code, Code::Upstream);
    }
}

#[cfg(test)]
#[cfg(feature = "testkit")]
mod clients {
    use super::tests::{CLIENT, ISSUER, NONCE, claims, keys, sign};
    use super::*;
    use crate::testing::serve;
    use axum::extract::Request;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use serde_json::{Value, json};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use yn_core::error::Code;

    struct Asked {
        line: String,
        authorization: String,
        body: String,
    }

    impl Asked {
        fn form(&self) -> HashMap<String, String> {
            url::form_urlencoded::parse(self.body.as_bytes()).into_owned().collect()
        }
    }

    /// Stands in for Entra and Graph: answers by method and path, and notes what it was asked.
    #[derive(Clone, Default)]
    struct Entra {
        answers: Arc<Mutex<HashMap<String, (u16, String)>>>,
        asked: Arc<Mutex<Vec<Asked>>>,
    }

    impl Entra {
        fn answer(&self, line: &str, status: u16, body: impl ToString) {
            self.answers.lock().unwrap().insert(line.into(), (status, body.to_string()));
        }

        async fn take(self, request: Request) -> axum::response::Response {
            let line = format!("{} {}", request.method(), request.uri().path());
            let sent = request.headers().get("authorization");
            let authorization = sent.map(|v| v.to_str().unwrap().to_owned()).unwrap_or_default();
            let body = axum::body::to_bytes(request.into_body(), usize::MAX).await.unwrap();
            let body = String::from_utf8(body.to_vec()).unwrap();
            let answer = self.answers.lock().unwrap().get(&line).cloned();
            self.asked.lock().unwrap().push(Asked { line, authorization, body });
            let (status, body) = answer.unwrap_or((404, String::new()));
            (StatusCode::from_u16(status).unwrap(), [("content-type", "application/json")], body).into_response()
        }

        fn lines(&self) -> Vec<String> {
            self.asked.lock().unwrap().iter().map(|a| a.line.clone()).collect()
        }
    }

    const DISCOVERY: &str = "GET /v2.0/.well-known/openid-configuration";

    async fn entra() -> (Entra, String) {
        let fake = Entra::default();
        let taking = fake.clone();
        let router = axum::Router::new().fallback(move |request: Request| taking.clone().take(request));
        let url = serve(router).await;
        let found = json!({"issuer": ISSUER, "authorization_endpoint": format!("{url}/authorize"),
            "token_endpoint": format!("{url}/token"), "jwks_uri": format!("{url}/keys")});
        fake.answer(DISCOVERY, 200, found);
        fake.answer("POST /token", 200, json!({"access_token": "app-token"}));
        fake.answer("GET /keys", 200, json!({"keys": [keys().0.jwk]}));
        (fake, url)
    }

    fn provider(url: &str) -> Provider {
        Provider::new(&format!("{url}/v2.0/"), CLIENT, "s3cret", 5).unwrap()
    }

    fn directory(url: &str) -> Directory {
        let (provider, graph) = (provider(url), format!("{url}/graph/"));
        Directory { provider, graph, tenant_domain: "example.onmicrosoft.com".into() }
    }

    fn code<T>(result: Result<T>) -> Option<Code> {
        result.err().map(|e| e.code)
    }

    #[tokio::test]
    async fn the_browser_is_sent_with_the_parameters_of_a_code_flow_with_a_challenge() {
        let (fake, url) = entra().await;
        let provider = provider(&url);
        let sent = provider.authorize_url("https://n.example/cb", "st", "no", "ve").await.unwrap();
        let sent = Url::parse(&sent).unwrap();
        assert_eq!(sent.path(), "/authorize");
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(b"ve"));
        let expected = [
            ("client_id", CLIENT),
            ("response_type", "code"),
            ("redirect_uri", "https://n.example/cb"),
            ("scope", "openid profile email"),
            ("state", "st"),
            ("nonce", "no"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ];
        let pairs: Vec<(String, String)> = sent.query_pairs().into_owned().collect();
        assert_eq!(pairs, expected.map(|(k, v)| (k.to_owned(), v.to_owned())));
        provider.authorize_url("r", "s", "n", "v").await.unwrap();
        assert_eq!(fake.lines(), [DISCOVERY], "discovery is asked once and kept");
    }

    #[tokio::test]
    async fn a_provider_without_a_readable_discovery_document_is_unavailable() {
        let (fake, url) = entra().await;
        fake.answer(DISCOVERY, 200, "not json");
        assert_eq!(code(provider(&url).discovery().await), Some(Code::Unavailable));
        assert_eq!(code(provider("http://127.0.0.1:1").discovery().await), Some(Code::Unavailable));
    }

    async fn redeem(url: &str) -> Result<Identity> {
        provider(url).redeem("the-code", "https://n.example/cb", NONCE, "ve").await
    }

    #[tokio::test]
    async fn a_code_is_exchanged_with_the_secret_and_verifier_for_a_checked_identity() {
        let (fake, url) = entra().await;
        fake.answer("POST /token", 200, json!({"id_token": sign(&claims(), &keys().0, "k")}));
        let who = redeem(&url).await.unwrap();
        assert_eq!((who.oid.as_str(), who.email.as_str()), ("o-1", "a@example.com"));
        let asked = fake.asked.lock().unwrap();
        let form = asked.iter().find(|a| a.line == "POST /token").unwrap().form();
        let expected = [
            ("grant_type", "authorization_code"),
            ("client_id", CLIENT),
            ("client_secret", "s3cret"),
            ("code", "the-code"),
            ("redirect_uri", "https://n.example/cb"),
            ("code_verifier", "ve"),
        ];
        assert_eq!(form, expected.map(|(k, v)| (k.to_owned(), v.to_owned())).into());
    }

    #[tokio::test]
    async fn a_code_the_provider_refuses_or_answers_unreadably_signs_nobody_in() {
        let (fake, url) = entra().await;
        let token = json!({"id_token": sign(&claims(), &keys().0, "k")});
        for (status, body) in [(400, token.to_string()), (200, "not json".to_owned())] {
            fake.answer("POST /token", status, body);
            assert_eq!(code(redeem(&url).await), Some(Code::Upstream), "{status}");
        }
        fake.answer("POST /token", 200, token);
        fake.answer("GET /keys", 200, "not json");
        assert_eq!(code(redeem(&url).await), Some(Code::Unavailable));
    }

    #[tokio::test]
    async fn creating_a_user_asks_graph_with_the_services_own_token() {
        let (fake, url) = entra().await;
        fake.answer("POST /graph/users", 201, json!({"id": "o-9"}));
        assert_eq!(directory(&url).create("a@example.com", "pw-1").await.unwrap(), "o-9");
        let asked = fake.asked.lock().unwrap();
        let form = asked[1].form();
        assert_eq!(form["grant_type"], "client_credentials");
        assert_eq!(form["scope"], "https://graph.microsoft.com/.default");
        assert_eq!((form["client_id"].as_str(), form["client_secret"].as_str()), (CLIENT, "s3cret"));
        assert_eq!(
            (asked[2].line.as_str(), asked[2].authorization.as_str()),
            ("POST /graph/users", "Bearer app-token")
        );
        let user: Value = serde_json::from_str(&asked[2].body).unwrap();
        let expected = json!({"accountEnabled": true, "displayName": "a@example.com", "mail": "a@example.com",
            "identities": [{"signInType": "emailAddress", "issuer": "example.onmicrosoft.com",
                "issuerAssignedId": "a@example.com"}],
            "passwordProfile": {"password": "pw-1", "forceChangePasswordNextSignIn": true},
            "passwordPolicies": "DisablePasswordExpiration"});
        assert_eq!(user, expected);
    }

    #[tokio::test]
    async fn what_graph_says_to_a_new_user_becomes_what_the_admin_is_told() {
        let (fake, url) = entra().await;
        let graph = directory(&url);
        let answers = [
            (400, Code::Conflict),
            (409, Code::Conflict),
            (403, Code::Unavailable),
            (429, Code::Unavailable),
            (500, Code::Unavailable),
        ];
        for (status, expected) in answers {
            fake.answer("POST /graph/users", status, json!({"id": "o-9"}));
            assert_eq!(code(graph.create("a@example.com", "pw").await), Some(expected), "{status}");
        }
        fake.answer("POST /graph/users", 201, "not json");
        assert_eq!(code(graph.create("a@example.com", "pw").await), Some(Code::Unavailable));
    }

    #[tokio::test]
    async fn a_user_is_enabled_disabled_and_deleted_by_object_id() {
        let (fake, url) = entra().await;
        let graph = directory(&url);
        fake.answer("PATCH /graph/users/o-9", 204, "");
        graph.set_enabled("o-9", false).await.unwrap();
        assert_eq!(fake.asked.lock().unwrap().last().unwrap().body, r#"{"accountEnabled":false}"#);
        fake.answer("PATCH /graph/users/o-9", 404, "");
        assert_eq!(code(graph.set_enabled("o-9", true).await), Some(Code::Unavailable));
        for status in [204, 404] {
            fake.answer("DELETE /graph/users/o-9", status, "");
            graph.delete("o-9").await.unwrap();
        }
        fake.answer("DELETE /graph/users/o-9", 403, "");
        assert_eq!(code(graph.delete("o-9").await), Some(Code::Unavailable));
    }

    #[tokio::test]
    async fn something_that_is_not_an_object_id_never_reaches_graph() {
        let (fake, url) = entra().await;
        let graph = directory(&url);
        for oid in ["", "a/b", "..", "a?x"] {
            assert_eq!(code(graph.delete(oid).await), Some(Code::Internal), "{oid:?}");
            assert_eq!(code(graph.set_enabled(oid, true).await), Some(Code::Internal), "{oid:?}");
        }
        assert!(!fake.lines().iter().any(|l| l.contains("/graph")));
    }

    #[tokio::test]
    async fn without_an_application_token_graph_is_not_called() {
        let (fake, url) = entra().await;
        for (status, body) in [(401, r#"{"access_token":"t"}"#), (200, "not json")] {
            fake.answer("POST /token", status, body);
            assert_eq!(code(directory(&url).delete("o-9").await), Some(Code::Unavailable), "{status}");
        }
        assert!(!fake.lines().iter().any(|l| l.contains("/graph")));
    }
}
