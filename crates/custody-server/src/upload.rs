//! tus 1.0 (core and creation). Bytes are hashed chunk by chunk as they arrive, and what
//! arrived before a broken connection is kept.

use crate::auth::Principal;
use crate::error::{Error, Result};
use crate::ledger::{now, Draft};
use crate::policy::Action;
use crate::store::{root_of, CHUNK};
use crate::App;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderName, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use custody_core::content::CHUNK_SIZE;
use custody_core::entry::{Capture, Event, FileRecord};
use custody_core::merkle::{leaf_hash, Hash};
use futures::StreamExt;
use std::collections::HashMap;
use std::sync::Arc;

pub const VERSION: &str = "1.0.0";

fn tus(name: &'static str) -> HeaderName {
    HeaderName::from_static(name)
}

fn number(headers: &HeaderMap, name: &str) -> Option<u64> {
    headers.get(name)?.to_str().ok()?.parse().ok()
}

fn check_version(headers: &HeaderMap) -> Result<()> {
    match headers.get("tus-resumable").and_then(|v| v.to_str().ok()) {
        Some(VERSION) => Ok(()),
        _ => Err(Error::BadRequest("Tus-Resumable: 1.0.0 is required")),
    }
}

pub async fn options(State(app): State<Arc<App>>) -> Response {
    (
        StatusCode::NO_CONTENT,
        [
            (tus("tus-resumable"), VERSION.to_string()),
            (tus("tus-version"), VERSION.to_string()),
            (tus("tus-extension"), "creation".to_string()),
            (tus("tus-max-size"), app.max_upload.to_string()),
        ],
    )
        .into_response()
}

fn metadata(headers: &HeaderMap) -> HashMap<String, String> {
    let text = headers
        .get("upload-metadata")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    text.split(',')
        .filter_map(|pair| {
            let (k, v) = pair.trim().split_once(' ')?;
            Some((k.to_string(), String::from_utf8(B64.decode(v).ok()?).ok()?))
        })
        .collect()
}

pub async fn create(
    State(app): State<Arc<App>>,
    who: Principal,
    headers: HeaderMap,
) -> Result<Response> {
    check_version(&headers)?;
    let length =
        number(&headers, "upload-length").ok_or(Error::BadRequest("Upload-Length is required"))?;
    if length > app.max_upload {
        return Err(Error::TooLarge);
    }
    let meta = metadata(&headers);
    let case = meta
        .get("case")
        .ok_or(Error::BadRequest("metadata needs case"))?;
    let name = meta
        .get("filename")
        .filter(|n| !n.is_empty() && n.len() <= 200);
    let name = name.ok_or(Error::BadRequest(
        "metadata needs a filename of at most 200 bytes",
    ))?;
    let media = meta
        .get("filetype")
        .map_or("application/octet-stream", String::as_str);
    if media.len() > 100 || !media.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(Error::BadRequest("bad filetype"));
    }
    app.authorize(&who, case, None, Action::Upload).await?;
    let id = crate::new_id();
    let db = app.db.get().await?;
    db.execute(
        "INSERT INTO uploads (id, case_id, actor, name, media_type, length) VALUES ($1, $2, $3, $4, $5, $6)",
        &[&id, case, &who.user, name, &media, &(length as i64)],
    )
    .await?;
    drop(db);
    if length == 0 {
        app.finish_upload(&id).await?;
    }
    let location = format!("/uploads/{id}");
    Ok((
        StatusCode::CREATED,
        [
            (header::LOCATION, location),
            (tus("tus-resumable"), VERSION.into()),
        ],
    )
        .into_response())
}

struct Upload {
    case: String,
    length: u64,
    received: u64,
    done: bool,
}

async fn find(app: &App, id: &str, who: &Principal) -> Result<Upload> {
    let db = app.db.get().await?;
    let row = db
        .query_opt(
            // A recording takes only what its camera signed, not bytes sent the tus way.
            "SELECT case_id, length, received, done FROM uploads WHERE id = $1 AND actor = $2 \
             AND NOT EXISTS (SELECT 1 FROM recordings WHERE upload_id = uploads.id)",
            &[&id, &who.user],
        )
        .await?
        .ok_or(Error::NotFound)?;
    Ok(Upload {
        case: row.get(0),
        length: row.get::<_, i64>(1) as u64,
        received: row.get::<_, i64>(2) as u64,
        done: row.get(3),
    })
}

fn progress(status: StatusCode, offset: u64, length: u64) -> Response {
    (
        status,
        [
            (tus("tus-resumable"), VERSION.to_string()),
            (tus("upload-offset"), offset.to_string()),
            (tus("upload-length"), length.to_string()),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
    )
        .into_response()
}

pub async fn head(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(id): Path<String>,
) -> Result<Response> {
    let upload = find(&app, &id, &who).await?;
    Ok(progress(StatusCode::OK, upload.received, upload.length))
}

pub async fn patch(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response> {
    check_version(&headers)?;
    if headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        != Some("application/offset+octet-stream")
    {
        return Err(Error::BadRequest(
            "Content-Type must be application/offset+octet-stream",
        ));
    }
    let offset =
        number(&headers, "upload-offset").ok_or(Error::BadRequest("Upload-Offset is required"))?;
    let _lock = app.lock_upload(&id)?;
    app.claim_upload(&id).await?;
    let done = receive(&app, &who, &id, offset, body).await;
    app.release_upload(&id).await?;
    done
}

/// The body of one PATCH, once this request alone may write to the upload.
async fn receive(
    app: &Arc<App>,
    who: &Principal,
    id: &str,
    offset: u64,
    body: Body,
) -> Result<Response> {
    let id = id.to_string();
    let upload = find(app, &id, who).await?;
    app.authorize(who, &upload.case, None, Action::Upload)
        .await?;
    if offset != upload.received {
        return Err(Error::Conflict(
            "Upload-Offset does not match what was received",
        ));
    }
    if upload.done {
        return Err(Error::Conflict("the upload is complete"));
    }

    let mut index = offset / CHUNK;
    let tail = (offset % CHUNK) as usize;
    let mut buffer = Vec::with_capacity(CHUNK as usize);
    if tail > 0 {
        let stored = app.chunks.get(&id, index).await?;
        buffer.extend_from_slice(
            stored
                .get(..tail)
                .ok_or_else(|| Error::Integrity(format!("chunk {index} of {id} is short")))?,
        );
    }

    let mut received = offset;
    let mut stream = body.into_data_stream();
    let mut broken = false;
    let mut overflow = false;
    while let Some(piece) = stream.next().await {
        let Ok(piece) = piece else {
            broken = true;
            break;
        };
        if piece.len() as u64 > upload.length - received {
            overflow = true;
            break;
        }
        received += piece.len() as u64;
        let mut rest = &piece[..];
        while !rest.is_empty() {
            let take = rest.len().min(CHUNK as usize - buffer.len());
            buffer.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            if buffer.len() == CHUNK as usize {
                let done_to = (index + 1) * CHUNK;
                app.keep_chunk(&id, index, std::mem::take(&mut buffer), done_to, true)
                    .await?;
                index += 1;
            }
        }
    }
    // What is left is the last chunk of the file, or a part of a chunk to continue later.
    if !buffer.is_empty() {
        app.keep_chunk(&id, index, buffer, received, received == upload.length)
            .await?;
    }
    if overflow {
        return Err(Error::TooLarge);
    }
    if !broken && received == upload.length {
        app.finish_upload(&id).await?;
    }
    Ok(progress(StatusCode::NO_CONTENT, received, upload.length))
}

impl App {
    /// Stores a chunk and then moves the offset. A crash in between only means the bytes are sent again.
    async fn keep_chunk(
        &self,
        id: &str,
        index: u64,
        data: Vec<u8>,
        received: u64,
        complete: bool,
    ) -> Result<()> {
        let hash = leaf_hash(&data);
        self.chunks.put(id, index, data.into()).await?;
        let mut db = self.db.get().await?;
        let tx = db.transaction().await?;
        // Progress only: what a crash loses is sent again. Not waiting for the disk here keeps
        // fifty uploads from holding up everyone's reads, and the commit that records the item
        // flushes these before it, so what the log says was received is as durable as before.
        tx.batch_execute("SET LOCAL synchronous_commit TO OFF")
            .await?;
        if complete {
            tx.execute(
                "INSERT INTO chunks (item_id, idx, hash) VALUES ($1, $2, $3) ON CONFLICT (item_id, idx) DO UPDATE SET hash = $3",
                &[&id, &(index as i64), &hash.as_slice()],
            )
            .await?;
        }
        tx.execute(
            "UPDATE uploads SET received = $2 WHERE id = $1",
            &[&id, &(received as i64)],
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Turns a complete upload into an item and records that it was received.
    pub(crate) async fn finish_upload(self: &Arc<Self>, id: &str) -> Result<()> {
        let mut db = self.db.get().await?;
        let mut log = self.ledger.writer(&db).await?;
        let tx = log.transaction(&mut db).await?;
        // The length of a recording is not known until it ends.
        tx.execute(
            "UPDATE uploads SET length = received WHERE id = $1 AND EXISTS (SELECT 1 FROM recordings WHERE upload_id = $1)",
            &[&id],
        )
        .await?;
        let row = tx
            .query_one("SELECT case_id, actor, name, media_type, length FROM uploads WHERE id = $1 AND NOT done", &[&id])
            .await?;
        let (case, actor, name, media_type): (String, String, String, String) =
            (row.get(0), row.get(1), row.get(2), row.get(3));
        let size = row.get::<_, i64>(4) as u64;
        let capture = tx
            .query_opt(
                "SELECT camera, head, links, closed, evidence FROM recordings WHERE upload_id = $1",
                &[&id],
            )
            .await?
            .map(|r| {
                let closed: bool = r.get(3);
                Capture {
                    camera: r.get(0),
                    head: r.get(1),
                    seconds: (r.get::<_, i64>(2) - i64::from(closed)) as u32,
                    closed,
                    tpm: r
                        .get::<_, Option<&str>>(4)
                        .and_then(|e| serde_json::from_str(e).ok())
                        .map(Box::new),
                }
            });
        let hashes: Vec<Hash> = self.chunk_hashes(&*tx, id).await?;
        if hashes.len() as u64 != size.div_ceil(CHUNK) {
            return Err(Error::Integrity(format!(
                "{id} has {} chunks for {size} bytes",
                hashes.len()
            )));
        }
        let file = FileRecord {
            name,
            media_type,
            size,
            chunk_size: CHUNK_SIZE,
            root: hex::encode(root_of(&hashes)),
        };
        let kind: String = tx
            .query_one("SELECT kind FROM cases WHERE id = $1", &[&case])
            .await?
            .get(0);
        let created = now();
        // A kind that has left the schedule keeps its files.
        let retain_until = crate::keeping::until(&created, self.retention.days(&kind).flatten());
        tx.execute(
            "INSERT INTO items (id, case_id, name, media_type, size, chunk_size, root, created_at, retain_until) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
            &[&id, &case, &file.name, &file.media_type, &(size as i64), &(CHUNK_SIZE as i32), &file.root, &created, &retain_until],
        )
        .await?;
        tx.execute("UPDATE uploads SET done = TRUE WHERE id = $1", &[&id])
            .await?;
        let is_video = file.media_type.starts_with("video/");
        let retention = Event::RetentionSet {
            policy: kind,
            until: retain_until,
        };
        for event in [Event::Received { file, capture }, retention] {
            let draft = Draft {
                actor: actor.clone(),
                case: case.clone(),
                item: Some(id.into()),
                event,
            };
            log.record(&tx, draft).await?;
        }
        log.commit(tx).await?;
        drop(log);
        drop(db);
        if is_video {
            self.start_job(crate::media::Kind::Preview, id, &actor)
                .await?;
        }
        Ok(())
    }
}
