//! A witness for cameras. It tries the chip of a camera for itself, as the service does, and
//! signs what it found: a reader who trusts the witness then need not take the service's word
//! that the camera's key is in a TPM.

use crate::Witness;
use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use custody_core::enrol::{self, Answer, Ask, Challenge};
use rsa::rand_core::OsRng;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Anyone may ask, so what is held for them is bounded.
const PENDING: usize = 100;
const PATIENCE: Duration = Duration::from_secs(300);

type Refused = (StatusCode, &'static str);

pub(crate) type Pending = HashMap<String, (Ask, String, Instant)>;

pub(crate) async fn challenge(
    State(witness): State<Arc<Witness>>,
    Json(ask): Json<Ask>,
) -> Result<Json<Challenge>, Refused> {
    let (credential, secret_sha256) = enrol::challenge(&mut OsRng, &witness.tpm_makers, &ask)
        .map_err(|why| (StatusCode::BAD_REQUEST, why))?;
    let id = hex::encode(rand::random::<[u8; 16]>());
    let mut pending = witness.pending.lock().expect("no panic while held");
    pending.retain(|_, (.., since)| since.elapsed() < PATIENCE);
    if pending.len() >= PENDING {
        return Err((StatusCode::TOO_MANY_REQUESTS, "too many cameras at once"));
    }
    pending.insert(id.clone(), (ask, secret_sha256, Instant::now()));
    Ok(Json(Challenge {
        id,
        credential: B64.encode(credential),
    }))
}

#[derive(Serialize)]
pub(crate) struct Statement {
    camera: String,
    statement: String,
}

pub(crate) async fn admit(
    State(witness): State<Arc<Witness>>,
    Json(answer): Json<Answer>,
) -> Result<Json<Statement>, Refused> {
    // One try for each challenge.
    let (ask, secret_sha256, _) = witness
        .pending
        .lock()
        .expect("no panic while held")
        .remove(&answer.id)
        .ok_or((StatusCode::NOT_FOUND, "no such challenge"))?;
    let admitted = enrol::admit(&ask, &secret_sha256, &answer, 0)
        .map_err(|why| (StatusCode::BAD_REQUEST, why))?;
    let certificate = B64
        .decode(&admitted.evidence.ek_certificate)
        .map_err(|_| (StatusCode::BAD_REQUEST, "a field is not base64"))?;
    let text = enrol::chip_statement(&admitted.camera, &certificate);
    let statement = witness
        .signer
        .state(&text)
        .map_err(|_| (StatusCode::BAD_REQUEST, "the camera cannot be named"))?;
    Ok(Json(Statement {
        camera: admitted.camera.encode(),
        statement,
    }))
}
