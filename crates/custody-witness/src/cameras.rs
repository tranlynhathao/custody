//! A witness for cameras. It tries the chip of a camera for itself, as the service does, and
//! signs what it found: a reader who trusts the witness then need not take the service's word
//! that the camera's key is in a TPM. And it keeps the newest link each camera it knows sends
//! while recording, which the service cannot take back: a recording it cuts short shows.

use crate::Witness;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use custody_core::bundle::valid_id;
use custody_core::camera::{CameraKey, Link};
use custody_core::enrol::{self, Answer, Ask, Challenge};
use rsa::rand_core::OsRng;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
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
    witness.learn(&admitted.camera).map_err(|_| FAILED)?;
    Ok(Json(Statement {
        camera: admitted.camera.encode(),
        statement,
    }))
}

const FAILED: Refused = (StatusCode::INTERNAL_SERVER_ERROR, "could not be kept");

impl Witness {
    /// The cameras whose links are kept: those named to it, and those it admitted.
    fn cameras(&self) -> Vec<CameraKey> {
        let folder = self.state.lock().expect("no panic while held");
        let admitted = std::fs::read_to_string(folder.join("cameras")).unwrap_or_default();
        let mut cameras = self.cameras.clone();
        cameras.extend(admitted.lines().filter_map(CameraKey::parse));
        cameras
    }

    fn learn(&self, camera: &CameraKey) -> std::io::Result<()> {
        if self.cameras().contains(camera) {
            return Ok(());
        }
        let folder = self.state.lock().expect("no panic while held");
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(folder.join("cameras"))?;
        writeln!(file, "{}", camera.encode())?;
        file.sync_all()
    }

    /// Keeps `note` if it is a later link of its recording than the one already kept.
    pub(crate) fn hear(&self, camera: &str, note: &str) -> Result<(), Refused> {
        let camera = CameraKey::parse(camera)
            .filter(|c| self.cameras().contains(c))
            .ok_or((StatusCode::NOT_FOUND, "unknown camera"))?;
        let (link, _) = Link::open(note, &camera)
            .ok_or((StatusCode::FORBIDDEN, "not signed by this camera"))?;
        if !valid_id(&link.recording) {
            return Err((StatusCode::BAD_REQUEST, "bad recording id"));
        }
        // Held until the newer link is on disk.
        let folder = self.state.lock().expect("no panic while held");
        let heard = folder.join("heard");
        std::fs::create_dir_all(&heard).map_err(|_| FAILED)?;
        let path = heard.join(&link.recording);
        if let Ok(kept) = std::fs::read_to_string(&path) {
            let (kept, _) = Link::open(&kept, &camera).ok_or((
                StatusCode::CONFLICT,
                "another camera has a recording of this name",
            ))?;
            if kept.seq >= link.seq {
                return Ok(());
            }
        }
        let temporary = path.with_extension("new");
        let written = std::fs::File::create(&temporary).and_then(|mut file| {
            file.write_all(note.as_bytes())?;
            file.sync_all()?;
            std::fs::rename(&temporary, &path)?;
            std::fs::File::open(&heard)?.sync_all()
        });
        written.map_err(|_| FAILED)
    }

    /// The newest link heard of a recording.
    pub(crate) fn heard(&self, recording: &str) -> Option<String> {
        if !valid_id(recording) {
            return None;
        }
        let folder = self.state.lock().expect("no panic while held");
        std::fs::read_to_string(folder.join("heard").join(recording)).ok()
    }
}

#[derive(Deserialize)]
pub(crate) struct Sent {
    camera: String,
    link: String,
}

pub(crate) async fn hear(
    State(witness): State<Arc<Witness>>,
    Json(sent): Json<Sent>,
) -> Result<(), Refused> {
    witness.hear(&sent.camera, &sent.link)
}

pub(crate) async fn heard(
    State(witness): State<Arc<Witness>>,
    Path(recording): Path<String>,
) -> Result<String, StatusCode> {
    witness.heard(&recording).ok_or(StatusCode::NOT_FOUND)
}
