//! Letting in a camera whose key is in a TPM. Three things are tried: the TPM's endorsement
//! certificate is signed by a maker the operator named; an attestation key sits in the TPM of
//! that certificate (only that TPM can open a secret sealed to both, `TPM2_MakeCredential`); and
//! the attestation key certifies that the camera's key is in the same TPM and cannot leave it.

use crate::auth::Principal;
use crate::error::{Error, Result};
use crate::policy::{self, Action};
use crate::App;
use aes::cipher::{AsyncStreamCipher, KeyIvInit};
use axum::extract::State;
use axum::Json;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use custody_core::camera::{CameraKey, Reading};
use custody_core::entry::{Event, TpmEvidence};
use custody_core::tpm;
use hmac::{Hmac, Mac};
use rsa::rand_core::{OsRng, RngCore};
use rsa::{Oaep, RsaPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::Arc;

/// TCG TPM 2.0 Part 1, 11.4.10: the key derivation with HMAC-SHA256 in counter mode.
fn kdfa(key: &[u8], label: &str, context: &[u8], bytes: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for counter in 1u32.. {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes any key");
        mac.update(&counter.to_be_bytes());
        mac.update(label.as_bytes());
        mac.update(&[0]);
        mac.update(context);
        mac.update(&(bytes as u32 * 8).to_be_bytes());
        out.extend_from_slice(&mac.finalize().into_bytes());
        if out.len() >= bytes {
            break;
        }
    }
    out.truncate(bytes);
    out
}

fn with_length(data: &[u8]) -> Vec<u8> {
    let mut out = (data.len() as u16).to_be_bytes().to_vec();
    out.extend_from_slice(data);
    out
}

/// `TPM2_MakeCredential` without a TPM (Part 1, 24): a secret that only the TPM with `ek` can
/// read, and only for the key named `name` loaded in it. In the file format of `tpm2-tools`.
fn seal(ek: &RsaPublicKey, name: &[u8], secret: &[u8]) -> Result<Vec<u8>> {
    let mut seed = [0; 32];
    OsRng.fill_bytes(&mut seed);
    let sealed_seed = ek
        .encrypt(
            &mut OsRng,
            Oaep::new_with_label::<Sha256, _>("IDENTITY\0"),
            &seed,
        )
        .map_err(|_| Error::BadRequest("the endorsement key cannot be used"))?;
    let mut identity = with_length(secret);
    let symmetric = kdfa(&seed, "STORAGE", name, 16);
    cfb_mode::Encryptor::<aes::Aes128>::new_from_slices(&symmetric, &[0; 16])
        .expect("a key and a block of 16 bytes")
        .encrypt(&mut identity);
    let integrity = kdfa(&seed, "INTEGRITY", &[], 32);
    let mut mac = Hmac::<Sha256>::new_from_slice(&integrity).expect("HMAC takes any key");
    mac.update(&identity);
    mac.update(name);
    let mut credential = with_length(&mac.finalize().into_bytes());
    credential.extend_from_slice(&identity);
    let mut file = 0xbadc_c0de_u32.to_be_bytes().to_vec();
    file.extend_from_slice(&1u32.to_be_bytes());
    file.extend_from_slice(&with_length(&credential));
    file.extend_from_slice(&with_length(&sealed_seed));
    Ok(file)
}

fn bytes(field: &str) -> Result<Vec<u8>> {
    B64.decode(field)
        .map_err(|_| Error::BadRequest("a field is not base64"))
}

fn allowed(who: &Principal) -> Result<()> {
    match policy::allows(&who.roles, None, Action::EnrolCamera) {
        true => Ok(()),
        false => Err(Error::Forbidden),
    }
}

#[derive(Deserialize)]
pub struct Ask {
    name: String,
    ek_certificate: String,
    attestation_key: String,
}

#[derive(Serialize)]
pub struct Challenge {
    id: String,
    credential: String,
}

/// The first half: checks the TPM's certificate and seals a secret to it.
pub async fn challenge(
    State(app): State<Arc<App>>,
    who: Principal,
    Json(ask): Json<Ask>,
) -> Result<Json<Challenge>> {
    allowed(&who)?;
    if ask.name.len() > 200 || ask.name.is_empty() {
        return Err(Error::BadRequest("a name of at most 200 bytes is required"));
    }
    let certificate = bytes(&ask.ek_certificate)?;
    if !app
        .tpm_makers
        .iter()
        .any(|ca| tpm::signed_by(&certificate, ca))
    {
        return Err(Error::BadRequest(
            "the TPM's certificate is not signed by a maker this service trusts",
        ));
    }
    let ek =
        tpm::rsa_key(&certificate).ok_or(Error::BadRequest("the endorsement key is not RSA"))?;
    let area = bytes(&ask.attestation_key)?;
    if !tpm::Public::parse(&area).is_some_and(|k| k.stays_in_its_tpm()) {
        return Err(Error::BadRequest(
            "the attestation key is not one that stays in its TPM",
        ));
    }
    let mut secret = [0; 32];
    OsRng.fill_bytes(&mut secret);
    let credential = seal(&ek, &tpm::name(&area), &secret)?;
    let id = crate::new_id();
    let db = app.db.get().await?;
    db.execute(
        "INSERT INTO camera_challenges (id, actor, name, ek_certificate, attestation_key, secret_sha256) \
         VALUES ($1, $2, $3, $4, $5, $6)",
        &[&id, &who.user, &ask.name, &ask.ek_certificate, &ask.attestation_key, &hex::encode(Sha256::digest(secret))],
    )
    .await?;
    Ok(Json(Challenge {
        id,
        credential: B64.encode(credential),
    }))
}

#[derive(Deserialize)]
pub struct Answer {
    id: String,
    secret: String,
    camera_key: String,
    certify: String,
    signature: String,
    /// The camera key's time attestation over the SHA-256 of the challenge's id, and its
    /// signature.
    time: String,
    time_signature: String,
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
    let (name, ek_certificate, attestation_key, expected): (String, String, String, String) =
        (row.get(0), row.get(1), row.get(2), row.get(3));
    if hex::encode(Sha256::digest(bytes(&answer.secret)?)) != expected {
        return Err(Error::BadRequest(
            "the TPM did not open the secret: the attestation key is not in it",
        ));
    }
    let attester = tpm::Public::parse(&bytes(&attestation_key)?)
        .ok_or(Error::BadRequest("bad attestation key"))?;
    let area = bytes(&answer.camera_key)?;
    let camera = tpm::Public::parse(&area)
        .filter(tpm::Public::stays_in_its_tpm)
        .ok_or(Error::BadRequest(
            "the camera's key is not one that stays in its TPM",
        ))?;
    let certify = bytes(&answer.certify)?;
    let signature =
        tpm::signature(&bytes(&answer.signature)?).ok_or(Error::BadRequest("bad signature"))?;
    let certified = tpm::Attest::parse(&certify).is_some_and(|a| {
        a.attested
            == tpm::Attested::Certify {
                name: tpm::name(&area),
            }
    }) && tpm::signed(&attester.point, &certify, &signature);
    if !certified {
        return Err(Error::BadRequest(
            "the attestation key did not certify this key",
        ));
    }
    let time = bytes(&answer.time)?;
    let time_signature = tpm::signature(&bytes(&answer.time_signature)?)
        .ok_or(Error::BadRequest("bad signature"))?;
    let reading = tpm::Attest::parse(&time)
        .filter(|a| {
            a.attested == tpm::Attested::Time
                && a.extra == Sha256::digest(answer.id.as_bytes()).as_slice()
                && tpm::signed(&camera.point, &time, &time_signature)
        })
        .ok_or(Error::BadRequest("the camera's key did not sign the time"))?;
    let key = CameraKey::Tpm {
        name,
        point: camera.point,
    };
    // Parsing again refuses a name that does not fit in a key.
    let key = CameraKey::parse(&key.encode()).ok_or(Error::BadRequest(
        "a camera's name has no spaces or plus signs",
    ))?;
    let evidence = TpmEvidence {
        ek_certificate,
        attestation_key,
        camera_key: answer.camera_key,
        certify: answer.certify,
        signature: B64.encode(signature),
        before: Reading {
            time_ms: now_ms(),
            clock: reading.clock.clock,
            resets: reading.clock.resets,
        },
    };
    let text = serde_json::to_string(&evidence).map_err(|_| Error::BadRequest("bad evidence"))?;
    let db = app.db.get().await?;
    let new = db
        .execute(
            "INSERT INTO cameras (key, evidence, time_ms, clock, resets) VALUES ($1, $2, $3, $4, $5) ON CONFLICT (key) DO NOTHING",
            &[
                &key.encode(),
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
    let event = Event::CameraEnrolled {
        camera: key.encode(),
        ek_certificate_sha256: hex::encode(Sha256::digest(bytes(&evidence.ek_certificate)?)),
    };
    app.record(&who.user, "", None, event).await?;
    Ok(Json(Enrolled {
        camera: key.encode(),
    }))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}
