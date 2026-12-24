//! OIDC access tokens: a signature from the issuer's JWKS, issuer, audience and expiry.

use crate::error::Error;
use crate::policy::Global;
use crate::App;
use anyhow::{anyhow, Context};
use axum::extract::FromRequestParts;
use axum::http::{header, request::Parts};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{
    decode, decode_header, Algorithm, DecodingKey, EncodingKey, Header, Validation,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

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
    keys: Mutex<(JwkSet, Option<Instant>)>,
}

impl Auth {
    pub fn with_keys(issuer: &str, audience: &str, keys: JwkSet) -> Self {
        Self {
            issuer: issuer.into(),
            audience: audience.into(),
            jwks_url: None,
            keys: Mutex::new((keys, None)),
        }
    }

    /// `jwks` is a URL or a file.
    pub async fn load(issuer: &str, audience: &str, jwks: &str) -> anyhow::Result<Self> {
        if jwks.starts_with("https://") || jwks.starts_with("http://") {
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

    async fn key(&self, kid: &str) -> Option<jsonwebtoken::jwk::Jwk> {
        let mut guard = self.keys.lock().await;
        if guard.0.find(kid).is_none() {
            // An issuer rotates its keys; ask again, but not for every unknown token.
            if let Some(url) = &self.jwks_url {
                if guard
                    .1
                    .is_none_or(|t| t.elapsed() > Duration::from_secs(60))
                {
                    guard.1 = Some(Instant::now());
                    if let Ok(keys) = fetch(url).await {
                        guard.0 = keys;
                    }
                }
            }
        }
        guard.0.find(kid).cloned()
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

async fn fetch(url: &str) -> anyhow::Result<JwkSet> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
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
