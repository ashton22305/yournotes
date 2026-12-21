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

    pub async fn authorize_url(&self, redirect: &str, state: &str, nonce: &str, verifier: &str) -> Result<String> {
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

    /// Exchanges the code and checks the ID token: signature, issuer, audience, expiry and nonce.
    pub async fn redeem(&self, code: &str, redirect: &str, nonce: &str, verifier: &str) -> Result<Identity> {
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
        if response.status().is_server_error() || response.status().as_u16() == 429 {
            return Err(down());
        }
        Ok(response)
    }

    /// Returns the new account's object id.
    pub async fn create(&self, email: &str, password: &str) -> Result<String> {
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

    pub async fn set_enabled(&self, oid: &str, enabled: bool) -> Result<()> {
        let body = serde_json::json!({"accountEnabled": enabled});
        let response = self.call(reqwest::Method::PATCH, &format!("/users/{}", segment(oid)?), Some(body)).await?;
        response.status().is_success().then_some(()).ok_or_else(down)
    }

    /// Already gone counts as done.
    pub async fn delete(&self, oid: &str) -> Result<()> {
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
mod tests {
    use super::*;
    use jsonwebtoken::{EncodingKey, Header};
    use rsa::pkcs1::EncodeRsaPrivateKey;
    use rsa::traits::PublicKeyParts;
    use serde_json::{Value, json};
    use std::sync::OnceLock;

    const ISSUER: &str = "https://issuer.example/v2.0";
    const CLIENT: &str = "client-1";
    const NONCE: &str = "nonce-1";

    struct Key {
        encoding: EncodingKey,
        jwk: Value,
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
    fn keys() -> &'static (Key, Key) {
        static KEYS: OnceLock<(Key, Key)> = OnceLock::new();
        KEYS.get_or_init(|| (key("k"), key("k")))
    }

    fn published() -> JwkSet {
        serde_json::from_value(json!({"keys": [keys().0.jwk]})).unwrap()
    }

    fn now() -> i64 {
        time::OffsetDateTime::now_utc().unix_timestamp()
    }

    fn claims() -> Value {
        json!({"iss": ISSUER, "aud": CLIENT, "exp": now() + 600, "oid": "o-1", "email": "a@example.com",
            "nonce": NONCE, "roles": []})
    }

    fn sign(claims: &Value, signer: &Key, kid: &str) -> String {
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
