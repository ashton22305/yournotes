//! Just enough OpenID Connect and Microsoft Graph for Entra External ID. Tests point the same
//! code at the fake provider.

use crate::error::{Dependency, Error, Result};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, jwk::JwkSet};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use url::Url;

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

impl Provider {
    /// `authority` is the issuer base, such as `https://<tenant>.ciamlogin.com/<tenant-id>/v2.0`.
    pub fn new(authority: &str, client_id: &str, client_secret: &str) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(20))
                .build()
                .expect("an HTTP client"),
            discovery_url: format!("{}/.well-known/openid-configuration", authority.trim_end_matches('/')),
            client_id: client_id.into(),
            client_secret: client_secret.into(),
            found: Default::default(),
        }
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
        #[derive(Deserialize)]
        struct Tokens {
            id_token: String,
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
        let discovery = self.discovery().await?;
        let response = self
            .http
            .post(&discovery.token_endpoint)
            .form(&[
                ("grant_type", "authorization_code"),
                ("client_id", &self.client_id),
                ("client_secret", &self.client_secret),
                ("code", code),
                ("redirect_uri", redirect),
                ("code_verifier", verifier),
            ])
            .send()
            .await
            .map_err(|_| down())?;
        if !response.status().is_success() {
            return Err(refused());
        }
        let tokens: Tokens = response.json().await.map_err(|_| refused())?;
        let header = jsonwebtoken::decode_header(&tokens.id_token).map_err(|_| refused())?;
        let keys: JwkSet = self
            .http
            .get(&discovery.jwks_uri)
            .send()
            .await
            .map_err(|_| down())?
            .json()
            .await
            .map_err(|_| down())?;
        let jwk = header.kid.as_deref().and_then(|kid| keys.find(kid)).ok_or_else(refused)?;
        let key = DecodingKey::from_jwk(jwk).map_err(|_| refused())?;
        let mut rules = Validation::new(Algorithm::RS256);
        rules.set_audience(&[&self.client_id]);
        rules.set_issuer(&[&discovery.issuer]);
        rules.set_required_spec_claims(&["exp", "aud", "iss"]);
        let claims = jsonwebtoken::decode::<Claims>(&tokens.id_token, &key, &rules)
            .map_err(|_| refused())?
            .claims;
        if claims.nonce.as_deref() != Some(nonce) {
            return Err(refused());
        }
        Ok(Identity {
            oid: claims.oid.ok_or_else(refused)?,
            email: claims.email.or(claims.preferred_username).ok_or_else(refused)?,
            is_admin: claims.roles.iter().any(|r| r == "admin"),
        })
    }

    async fn app_token(&self, scope: &str) -> Result<String> {
        #[derive(Deserialize)]
        struct Token {
            access_token: String,
        }
        let response = self
            .http
            .post(&self.discovery().await?.token_endpoint)
            .form(&[
                ("grant_type", "client_credentials"),
                ("client_id", &self.client_id),
                ("client_secret", &self.client_secret),
                ("scope", scope),
            ])
            .send()
            .await
            .map_err(|_| down())?;
        if !response.status().is_success() {
            return Err(down());
        }
        Ok(response.json::<Token>().await.map_err(|_| down())?.access_token)
    }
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
    async fn call(&self, method: reqwest::Method, path: &str, body: Option<serde_json::Value>) -> Result<reqwest::Response> {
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
        #[derive(Deserialize)]
        struct Created {
            id: String,
        }
        let body = serde_json::json!({
            "accountEnabled": true,
            "displayName": email,
            "mail": email,
            "identities": [{"signInType": "emailAddress", "issuer": self.tenant_domain, "issuerAssignedId": email}],
            "passwordProfile": {"password": password, "forceChangePasswordNextSignIn": true},
            "passwordPolicies": "DisablePasswordExpiration",
        });
        let response = self.call(reqwest::Method::POST, "/users", Some(body)).await?;
        if response.status().as_u16() == 400 || response.status().as_u16() == 409 {
            return Err(Error::conflict("The sign-in provider wouldn't create that account. Check the address isn't already in use."));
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
        (response.status().is_success() || response.status().as_u16() == 404)
            .then_some(())
            .ok_or_else(down)
    }
}

/// An object id goes into a path, so it must be nothing but an id.
fn segment(oid: &str) -> Result<&str> {
    let ok = !oid.is_empty() && oid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    ok.then_some(oid).ok_or_else(|| Error::internal("bad object id"))
}
