//! A recording that arrives while the camera makes it, one signed second at a time. A second is
//! taken only if its link is signed by a known camera, follows the link before it and matches
//! the bytes. What was taken stays provable if the camera never sends the rest.

use crate::auth::Principal;
use crate::error::{Error, Result};
use crate::policy::Action;
use crate::store::CHUNK;
use crate::App;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use custody_core::bundle::valid_id;
use custody_core::camera::{sha256_hex, CameraKey, Chain, Reading};
use custody_core::entry::TpmEvidence;
use custody_core::merkle::leaf_hash;
use serde::Serialize;
use std::sync::Arc;

/// The most one second of footage may weigh.
const SECOND_LIMIT: usize = 16 << 20;
const MEDIA_TYPE: &str = "video/mp2t";

#[derive(Serialize)]
pub struct Progress {
    /// The number of the link the service expects next.
    pub next: u32,
    pub closed: bool,
    /// The item, once the recording has become one.
    pub item: Option<String>,
}

struct Recording {
    upload: String,
    case: String,
    actor: String,
    camera: String,
    chain: Chain,
    received: u64,
    done: bool,
}

impl Recording {
    fn progress(&self) -> Progress {
        Progress {
            next: self.chain.links,
            closed: self.chain.closed,
            item: self.done.then(|| self.upload.clone()),
        }
    }
}

async fn find(app: &App, recording: &str) -> Result<Option<Recording>> {
    let db = app.db.get().await?;
    let row = db
        .query_opt(
            "SELECT u.id, u.case_id, u.actor, r.camera, r.links, r.closed, r.head, u.received, u.done \
             FROM recordings r JOIN uploads u ON u.id = r.upload_id WHERE r.recording = $1",
            &[&recording],
        )
        .await?;
    Ok(row.map(|row| Recording {
        upload: row.get(0),
        case: row.get(1),
        actor: row.get(2),
        camera: row.get(3),
        chain: Chain {
            recording: recording.to_string(),
            links: row.get::<_, i64>(4) as u32,
            closed: row.get(5),
            head: row.get(6),
            ..Chain::default()
        },
        received: row.get::<_, i64>(7) as u64,
        done: row.get(8),
    }))
}

/// The recording, if it is this person's and they may still add to the case.
async fn mine(app: &App, who: &Principal, recording: &str) -> Result<Recording> {
    let found = find(app, recording).await?.ok_or(Error::NotFound)?;
    if found.actor != who.user {
        return Err(Error::NotFound);
    }
    app.authorize(who, &found.case, None, Action::Upload)
        .await?;
    Ok(found)
}

fn header(headers: &HeaderMap, name: &str) -> Result<String> {
    headers
        .get(name)
        .and_then(|v| B64.decode(v.as_bytes()).ok())
        .and_then(|v| String::from_utf8(v).ok())
        .ok_or(Error::BadRequest(
            "Custody-Link, Custody-Camera and Custody-Name are required, in base64",
        ))
}

/// PUT of one second: its link in a header, its footage as the body.
pub async fn second(
    State(app): State<Arc<App>>,
    who: Principal,
    Path((case, recording, seq)): Path<(String, String, u32)>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<Progress>> {
    if !valid_id(&recording) {
        return Err(Error::BadRequest("bad recording id"));
    }
    app.authorize(&who, &case, None, Action::Upload).await?;
    let note = header(&headers, "custody-link")?;
    let camera = header(&headers, "custody-camera")?;
    let data = axum::body::to_bytes(body, SECOND_LIMIT)
        .await
        .map_err(|_| Error::TooLarge)?;

    let found = find(&app, &recording).await?;
    let upload = match &found {
        Some(r) if r.case == case && r.actor == who.user => r.upload.clone(),
        Some(_) => return Err(Error::NotFound),
        None => begin(&app, &who, &case, &recording, &camera, &headers, &note).await?,
    };
    let _lock = app.lock_upload(&upload)?;
    app.claim_upload(&upload).await?;
    let taken = take(&app, &recording, seq, &note, &data).await;
    app.release_upload(&upload).await?;
    taken.map(Json)
}

/// For a camera whose key is in a TPM: what showed it, with the newest readings of its clocks,
/// as the recording's entry will carry it.
async fn evidence(app: &App, camera: &str) -> Result<Option<String>> {
    let db = app.db.get().await?;
    let Some(row) = db
        .query_opt(
            "SELECT evidence, time_ms, clock, resets FROM cameras WHERE key = $1",
            &[&camera],
        )
        .await?
    else {
        return Ok(None);
    };
    let broken = || Error::Integrity("camera evidence".into());
    let mut evidence: TpmEvidence =
        serde_json::from_str(row.get::<_, &str>(0)).map_err(|_| broken())?;
    evidence.before = Reading {
        time_ms: row.get::<_, i64>(1) as u64,
        clock: row.get::<_, i64>(2) as u64,
        resets: row.get::<_, i64>(3) as u32,
    };
    Ok(Some(
        serde_json::to_string(&evidence).map_err(|_| broken())?,
    ))
}

/// Opens a recording, after checking that its first link is signed by a camera that is known.
async fn begin(
    app: &App,
    who: &Principal,
    case: &str,
    recording: &str,
    camera: &str,
    headers: &HeaderMap,
    note: &str,
) -> Result<String> {
    let evidence = evidence(app, camera).await?;
    if evidence.is_none() && !app.cameras.iter().any(|k| k == camera) {
        return Err(Error::BadRequest("this camera is not known to the service"));
    }
    let key = CameraKey::parse(camera).ok_or(Error::BadRequest("bad camera key"))?;
    let mut chain = Chain::default();
    let link = chain
        .push(note, &key)
        .map_err(|_| Error::BadRequest("the first link is not signed by this camera"))?;
    if link.recording != recording {
        return Err(Error::BadRequest("the link is of another recording"));
    }
    let name = header(headers, "custody-name")?;
    if name.is_empty() || name.len() > 200 {
        return Err(Error::BadRequest("a name of at most 200 bytes is required"));
    }
    let id = crate::new_id();
    let mut db = app.db.get().await?;
    let tx = db.transaction().await?;
    tx.execute(
        "INSERT INTO uploads (id, case_id, actor, name, media_type, length) VALUES ($1, $2, $3, $4, $5, $6)",
        &[&id, &case, &who.user, &name, &MEDIA_TYPE, &(app.max_upload as i64)],
    )
    .await?;
    tx.execute(
        "INSERT INTO recordings (upload_id, recording, camera, evidence) VALUES ($1, $2, $3, $4)",
        &[&id, &recording, &camera, &evidence],
    )
    .await?;
    tx.commit().await?;
    Ok(id)
}

/// Adds one second, once this request alone may write to the recording.
async fn take(
    app: &Arc<App>,
    recording: &str,
    seq: u32,
    note: &str,
    data: &[u8],
) -> Result<Progress> {
    let mut r = find(app, recording).await?.ok_or(Error::NotFound)?;
    if seq < r.chain.links {
        let db = app.db.get().await?;
        let stored: String = db
            .query_one(
                "SELECT note FROM links WHERE upload_id = $1 AND seq = $2",
                &[&r.upload, &i64::from(seq)],
            )
            .await?
            .get(0);
        // Sent again after an answer was lost: fine. A different link for the same second is not.
        return match stored == note {
            true => Ok(r.progress()),
            false => Err(Error::Conflict(
                "another link was already taken for this second",
            )),
        };
    }
    if seq > r.chain.links || r.done {
        return Err(Error::Conflict("not the second that is expected next"));
    }
    let key = CameraKey::parse(&r.camera).ok_or_else(|| Error::Integrity("camera key".into()))?;
    let link = r.chain.push(note, &key).map_err(|_| {
        Error::BadRequest("the link does not follow what was received, or is not the camera's")
    })?;
    if link.size != data.len() as u64 || link.sha256 != sha256_hex(data) {
        return Err(Error::BadRequest("the footage is not what the link signed"));
    }
    let received = r.received + data.len() as u64;
    if received > app.max_upload {
        return Err(Error::TooLarge);
    }

    // Chunks first: a crash in between only means the second is sent again.
    let mut index = r.received / CHUNK;
    let tail = (r.received % CHUNK) as usize;
    let mut buffer = Vec::with_capacity(CHUNK as usize);
    if tail > 0 && !data.is_empty() {
        let stored = app.chunks.get(&r.upload, index).await?;
        buffer.extend_from_slice(
            stored.get(..tail).ok_or_else(|| {
                Error::Integrity(format!("chunk {index} of {} is short", r.upload))
            })?,
        );
    }
    let mut hashes = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let take = rest.len().min(CHUNK as usize - buffer.len());
        buffer.extend_from_slice(&rest[..take]);
        rest = &rest[take..];
        if buffer.len() == CHUNK as usize || rest.is_empty() {
            hashes.push((index, leaf_hash(&buffer)));
            app.chunks
                .put(&r.upload, index, std::mem::take(&mut buffer).into())
                .await?;
            index += 1;
        }
    }
    let mut db = app.db.get().await?;
    let tx = db.transaction().await?;
    for (index, hash) in hashes {
        tx.execute(
            "INSERT INTO chunks (item_id, idx, hash) VALUES ($1, $2, $3) ON CONFLICT (item_id, idx) DO UPDATE SET hash = $3",
            &[&r.upload, &(index as i64), &hash.as_slice()],
        )
        .await?;
    }
    tx.execute(
        "UPDATE uploads SET received = $2 WHERE id = $1",
        &[&r.upload, &(received as i64)],
    )
    .await?;
    tx.execute(
        "UPDATE recordings SET links = $2, closed = $3, head = $4 WHERE upload_id = $1",
        &[
            &r.upload,
            &i64::from(r.chain.links),
            &r.chain.closed,
            &r.chain.head,
        ],
    )
    .await?;
    tx.execute(
        "INSERT INTO links (upload_id, seq, note) VALUES ($1, $2, $3)",
        &[&r.upload, &i64::from(seq), &note],
    )
    .await?;
    if let Some(reading) = r.chain.newest() {
        // The newest the camera's TPM has said, to hold its next recording against. A camera
        // clock set back does not move the mark back, and one set ahead not past this moment.
        tx.execute(
            "UPDATE cameras SET time_ms = LEAST($2, (extract(epoch FROM now()) * 1000)::bigint), clock = $3, resets = $4 \
             WHERE key = $1 AND clock < $3 AND time_ms <= $2",
            &[
                &r.camera,
                &(reading.time_ms as i64),
                &(reading.clock as i64),
                &i64::from(reading.resets),
            ],
        )
        .await?;
    }
    tx.commit().await?;
    drop(db);
    if r.chain.closed {
        app.finish_upload(&r.upload).await?;
        r.done = true;
    }
    Ok(r.progress())
}

pub async fn state(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(recording): Path<String>,
) -> Result<Json<Progress>> {
    Ok(Json(mine(&app, &who, &recording).await?.progress()))
}

/// Makes an item of a recording whose camera will send no more: it stopped, or lost power.
pub async fn finish(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(recording): Path<String>,
) -> Result<Json<Progress>> {
    let upload = mine(&app, &who, &recording).await?.upload;
    let _lock = app.lock_upload(&upload)?;
    app.claim_upload(&upload).await?;
    let finished = async {
        let r = find(&app, &recording).await?.ok_or(Error::NotFound)?;
        if !r.done {
            if r.received == 0 {
                return Err(Error::Conflict("no footage has been received"));
            }
            app.finish_upload(&r.upload).await?;
        }
        Ok(Recording { done: true, ..r }.progress())
    }
    .await;
    app.release_upload(&upload).await?;
    finished.map(Json)
}
