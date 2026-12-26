//! Letting in a camera whose key is in a TPM ([`custody_core::enrol`]), and writing down what
//! showed it.

use crate::auth::Principal;
use crate::error::{Error, Result};
use crate::policy::{self, Action};
use crate::App;
use axum::extract::State;
use axum::Json;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use custody_core::enrol::{self, Answer, Ask, Challenge};
use custody_core::entry::Event;
use rsa::rand_core::OsRng;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::sync::Arc;

fn allowed(who: &Principal) -> Result<()> {
    match policy::allows(&who.roles, None, Action::EnrolCamera) {
        true => Ok(()),
        false => Err(Error::Forbidden),
    }
}

/// The first half: checks the TPM's certificate and seals a secret to it.
pub async fn challenge(
    State(app): State<Arc<App>>,
    who: Principal,
    Json(ask): Json<Ask>,
) -> Result<Json<Challenge>> {
    allowed(&who)?;
    let (credential, secret_sha256) =
        enrol::challenge(&mut OsRng, &app.tpm_makers, &ask).map_err(Error::BadRequest)?;
    let id = crate::new_id();
    let db = app.db.get().await?;
    db.execute(
        "INSERT INTO camera_challenges (id, actor, name, ek_certificate, attestation_key, secret_sha256) \
         VALUES ($1, $2, $3, $4, $5, $6)",
        &[&id, &who.user, &ask.name, &ask.ek_certificate, &ask.attestation_key, &secret_sha256],
    )
    .await?;
    Ok(Json(Challenge {
        id,
        credential: B64.encode(credential),
    }))
}

#[derive(Serialize)]
pub struct Enrolled {
    camera: String,
}

/// The second half: the secret came back, and the camera's key is certified.
pub async fn enrol(
    State(app): State<Arc<App>>,
    who: Principal,
    Json(answer): Json<Answer>,
) -> Result<Json<Enrolled>> {
    allowed(&who)?;
    if answer.witnessed.len() > 8 || answer.witnessed.iter().any(|w| w.len() > 2000) {
        return Err(Error::BadRequest("too many or too long witness statements"));
    }
    let db = app.db.get().await?;
    // One try for each challenge.
    let row = db
        .query_opt(
            "DELETE FROM camera_challenges WHERE id = $1 AND actor = $2 RETURNING name, ek_certificate, attestation_key, secret_sha256",
            &[&answer.id, &who.user],
        )
        .await?
        .ok_or(Error::NotFound)?;
    drop(db);
    let ask = Ask {
        name: row.get(0),
        ek_certificate: row.get(1),
        attestation_key: row.get(2),
    };
    let secret_sha256: String = row.get(3);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let admitted = enrol::admit(&ask, &secret_sha256, &answer, now).map_err(Error::BadRequest)?;
    let (key, evidence) = (admitted.camera.encode(), admitted.evidence);
    let text = serde_json::to_string(&evidence).map_err(|_| Error::BadRequest("bad evidence"))?;
    let db = app.db.get().await?;
    let new = db
        .execute(
            "INSERT INTO cameras (key, evidence, time_ms, clock, resets) VALUES ($1, $2, $3, $4, $5) ON CONFLICT (key) DO NOTHING",
            &[
                &key,
                &text,
                &(evidence.before.time_ms as i64),
                &(evidence.before.clock as i64),
                &i64::from(evidence.before.resets),
            ],
        )
        .await?;
    drop(db);
    if new == 0 {
        return Err(Error::Conflict("this camera is already known"));
    }
    let certificate = B64
        .decode(&evidence.ek_certificate)
        .map_err(|_| Error::BadRequest("a field is not base64"))?;
    let event = Event::CameraEnrolled {
        camera: key.clone(),
        ek_certificate_sha256: hex::encode(Sha256::digest(certificate)),
    };
    app.record(&who.user, "", None, event).await?;
    Ok(Json(Enrolled { camera: key }))
}
