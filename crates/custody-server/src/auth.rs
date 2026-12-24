//! OIDC access tokens: a signature from the issuer's JWKS, issuer, audience and expiry.

use crate::error::Error;
use crate::policy::Global;
use crate::App;
use anyhow::{anyhow, Context};
use axum::extract::FromRequestParts;
use axum::http::{header, request::Parts};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use jsonwebtoken::jwk::{Jwk, JwkSet};
use jsonwebtoken::{
    decode, decode_header, Algorithm, DecodingKey, EncodingKey, Header, Validation,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, RwLock};

#[derive(Clone, Debug, Serialize)]
pub struct Principal {
    pub user: String,
    pub roles: Vec<Global>,
}

#[derive(Serialize, Deserialize)]
struct Claims {
    sub: String,
    iss: String,
    aud: String,
    exp: u64,
    #[serde(default)]
    roles: Vec<String>,
}

pub struct Auth {
    issuer: String,
    audience: String,
    jwks_url: Option<String>,
    keys: RwLock<JwkSet>,
    /// Held while the key set is fetched; holds the time of the last attempt.
    refresh: Mutex<Option<Instant>>,
}

impl Auth {
    pub fn with_keys(issuer: &str, audience: &str, keys: JwkSet) -> Self {
        Self {
            issuer: issuer.into(),
            audience: audience.into(),
            jwks_url: None,
            keys: RwLock::new(keys),
            refresh: Mutex::new(None),
        }
    }

    /// `jwks` is a file or a URL. Plain `http` is accepted only from this machine.
    pub async fn load(issuer: &str, audience: &str, jwks: &str) -> anyhow::Result<Self> {
        if jwks.contains("://") {
            anyhow::ensure!(
                safe_url(jwks),
                "the key set must come over https (or http from localhost): {jwks}"
            );
            let keys = fetch(jwks).await?;
            return Ok(Self {
                jwks_url: Some(jwks.into()),
                ..Self::with_keys(issuer, audience, keys)
            });
        }
        let keys = serde_json::from_slice(
            &tokio::fs::read(jwks)
                .await
                .with_context(|| format!("read {jwks}"))?,
        )?;
        Ok(Self::with_keys(issuer, audience, keys))
    }

    async fn key(&self, kid: &str) -> Option<Jwk> {
        if let Some(key) = self.keys.read().await.find(kid) {
            return Some(key.clone());
        }
        // An issuer rotates its keys. Only tokens with an unknown key wait for the new set,
        // and the issuer is asked at most once a minute.
        let url = self.jwks_url.as_ref()?;
        let mut last = self.refresh.lock().await;
        if last.is_none_or(|t| t.elapsed() > Duration::from_secs(60)) {
            *last = Some(Instant::now());
            if let Ok(keys) = fetch(url).await {
                *self.keys.write().await = keys;
            }
        }
        self.keys.read().await.find(kid).cloned()
    }

    pub async fn verify(&self, token: &str) -> Option<Principal> {
        let header = decode_header(token).ok()?;
        // Symmetric algorithms are excluded: a public key must never work as a secret.
        if !matches!(
            header.alg,
            Algorithm::RS256 | Algorithm::ES256 | Algorithm::EdDSA
        ) {
            return None;
        }
        let key = DecodingKey::from_jwk(&self.key(header.kid.as_deref()?).await?).ok()?;
        let mut validation = Validation::new(header.alg);
        validation.set_issuer(&[&self.issuer]);
        validation.set_audience(&[&self.audience]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        validation.leeway = 30;
        let claims = decode::<Claims>(token, &key, &validation).ok()?.claims;
        let roles = claims
            .roles
            .iter()
            .filter_map(|r| serde_json::from_value(serde_json::Value::String(r.clone())).ok())
            .collect();
        Some(Principal {
            user: claims.sub,
            roles,
        })
    }
}

fn safe_url(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| match u.scheme() {
        "https" => true,
        "http" => matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
        _ => false,
    })
}

async fn fetch(url: &str) -> anyhow::Result<JwkSet> {
    // A redirect could lead back to plain http.
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    Ok(client
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}

impl FromRequestParts<Arc<App>> for Principal {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self, Error> {
        let token = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .ok_or(Error::Unauthorized)?;
        app.auth.verify(token).await.ok_or(Error::Unauthorized)
    }
}

/// An Ed25519 issuer for tests and local use. A deployment points at its own identity provider.
pub struct DevIssuer {
    pub seed: [u8; 32],
}

impl DevIssuer {
    pub const ISSUER: &'static str = "https://issuer.custody.example";
    pub const AUDIENCE: &'static str = "custody";
    const KID: &'static str = "dev";

    pub fn jwks(&self) -> JwkSet {
        let public = custody_core::note::NoteSigner::new("dev", self.seed)
            .expect("a fixed name")
            .verifier();
        let x = URL_SAFE_NO_PAD.encode(public.public_bytes());
        serde_json::from_value(serde_json::json!({
            "keys": [{ "kty": "OKP", "crv": "Ed25519", "alg": "EdDSA", "use": "sig", "kid": Self::KID, "x": x }]
        }))
        .expect("a well-formed key set")
    }

    pub fn token(&self, user: &str, roles: &[&str], valid_for: i64) -> anyhow::Result<String> {
        // PKCS #8 wrapping of an Ed25519 seed.
        let mut der = hex::decode("302e020100300506032b657004220420")?;
        der.extend_from_slice(&self.seed);
        let claims = Claims {
            sub: user.into(),
            iss: Self::ISSUER.into(),
            aud: Self::AUDIENCE.into(),
            exp: u64::try_from(time::OffsetDateTime::now_utc().unix_timestamp() + valid_for)?,
            roles: roles.iter().map(|r| r.to_string()).collect(),
        };
        let header = Header {
            kid: Some(Self::KID.into()),
            ..Header::new(Algorithm::EdDSA)
        };
        jsonwebtoken::encode(&header, &claims, &EncodingKey::from_ed_der(&der))
            .map_err(|e| anyhow!(e))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn keys_are_not_fetched_over_an_open_network_in_clear() {
        for ok in [
            "https://idp.example/keys",
            "http://127.0.0.1:9000/keys",
            "http://localhost/keys",
            "http://[::1]/keys",
        ] {
            assert!(super::safe_url(ok), "{ok}");
        }
        for bad in [
            "http://idp.example/keys",
            "http://127.0.0.1.example/keys",
            "http://localhost@idp.example/",
            "ftp://x/y",
        ] {
            assert!(!super::safe_url(bad), "{bad}");
        }
    }
}
