//! Preview, face finding and hidden copies. The work runs one job at a time, on a verified
//! copy of the file in a temporary directory, and what it makes is tied into the log.

use crate::auth::Principal;
use crate::error::{Error, Result};
use crate::ledger::{now, Draft};
use crate::policy::Action;
use crate::store::{root_of, CHUNK};
use crate::App;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use custody_core::content::CHUNK_SIZE;
use custody_core::entry::{Entry, Event, FileRecord};
use custody_core::merkle::leaf_hash;
use custody_video::detect::{self, Detector};
use custody_video::ffmpeg::{self, Limits};
use custody_video::person::PersonDetector;
use custody_video::redact::{self, Plates};
use custody_video::speech::{self, Word};
use custody_video::track::{Kind as Area, Regions};
use futures::StreamExt;
use object_store::{path::Path as Key, ObjectStore, PutPayload};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const SERVICE: &str = "service";

/// What a person asked to be looked for besides faces.
#[derive(Clone, Copy, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Wanted {
    pub screens: bool,
    pub plates: bool,
}

#[derive(Clone, Copy)]
pub enum Kind {
    Preview,
    Detect(Wanted),
    Render,
    Transcribe,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Preview => "preview",
            Kind::Detect(_) => "detect",
            Kind::Render => "render",
            Kind::Transcribe => "transcribe",
        }
    }
}

/// A directory that is removed with everything in it.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Self> {
        let path = std::env::temp_dir().join(format!("custody-{}", crate::new_id()));
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|e| anyhow::anyhow!("temporary directory: {e}"))?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.0) {
            tracing::warn!("leftover copy of evidence in {}: {e}", self.0.display());
        }
    }
}

fn io(e: std::io::Error) -> Error {
    Error::Internal(e.into())
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> Result<T> {
    Ok(tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| anyhow::anyhow!(e))??)
}

/// What the name of a redacted copy says about it.
fn taken_out(regions: &Regions) -> String {
    let shows = |kind| regions.tracks.iter().any(|t| t.on && t.kind == kind);
    let mut things: Vec<&str> = [
        (Area::Face, "faces"),
        (Area::Screen, "screens"),
        (Area::Plate, "plates"),
    ]
    .into_iter()
    .filter_map(|(kind, name)| shows(kind).then_some(name))
    .collect();
    if !regions.sound.is_empty() {
        if things.is_empty() {
            return "sound removed".into();
        }
        things.push("sound");
    }
    match things.split_last() {
        None => "faces hidden".into(),
        Some((last, [])) => format!("{last} hidden"),
        Some((last, before)) => format!("{} and {last} hidden", before.join(", ")),
    }
}

fn derived_key(item: &str, name: &str) -> Key {
    Key::from(format!("derived/{item}/{name}"))
}

impl App {
    /// A copy of the file on disk, every chunk checked against the log.
    async fn materialize(&self, item: &str, size: u64, into: &Scratch) -> Result<PathBuf> {
        let hashes = self.checked_hashes(item).await?;
        let path = into.0.join("source");
        let mut file = tokio::fs::File::create(&path).await.map_err(io)?;
        let mut stream = std::pin::pin!(self.chunks.read(item.to_string(), hashes, 0, size));
        while let Some(piece) = stream.next().await {
            file.write_all(&piece?).await.map_err(io)?;
        }
        file.flush().await.map_err(io)?;
        Ok(path)
    }

    /// Queues a job and returns at once.
    pub async fn start_job(self: &Arc<Self>, kind: Kind, item: &str, who: &str) -> Result<String> {
        let id = crate::new_id();
        let db = self.db.get().await?;
        let busy = db
            .query_opt("SELECT id FROM jobs WHERE item_id = $1 AND kind = $2 AND status IN ('queued', 'running')", &[&item, &kind.name()])
            .await?;
        if busy.is_some() {
            return Err(Error::Conflict("this is already being done"));
        }
        let queued = db
            .execute(
                "INSERT INTO jobs (id, item_id, kind, actor, status, created_at, instance) VALUES ($1, $2, $3, $4, 'queued', $5, $6) \
                 ON CONFLICT DO NOTHING",
                &[&id, &item, &kind.name(), &who, &now(), &self.instance],
            )
            .await?;
        if queued == 0 {
            return Err(Error::Conflict("this is already being done"));
        }
        let (app, job, item, who) = (self.clone(), id.clone(), item.to_string(), who.to_string());
        tokio::spawn(async move {
            let Ok(_turn) = app.media.acquire().await else {
                return;
            };
            let _ = app.set_job(&job, "running", None, None).await;
            let outcome = match kind {
                Kind::Preview => app.make_preview(&item).await.map(|()| None),
                Kind::Detect(wanted) => app.detect(&item, wanted).await.map(|()| None),
                Kind::Render => app.render(&item, &who).await.map(Some),
                Kind::Transcribe => app.write_out(&item).await.map(|()| None),
            };
            let _ = match outcome {
                Ok(result) => app.set_job(&job, "done", None, result.as_deref()).await,
                Err(e) => {
                    tracing::warn!("{} of {item}: {e:#}", kind.name());
                    app.set_job(&job, "failed", Some(&e.to_string()), None)
                        .await
                }
            };
        });
        Ok(id)
    }

    async fn set_job(
        &self,
        id: &str,
        status: &str,
        error: Option<&str>,
        result: Option<&str>,
    ) -> Result<()> {
        let db = self.db.get().await?;
        db.execute(
            "UPDATE jobs SET status = $2, error = $3, result_item = $4 WHERE id = $1",
            &[&id, &status, &error, &result],
        )
        .await?;
        Ok(())
    }

    /// The case, size and name of an item that still has content.
    async fn live_item(&self, item: &str) -> Result<(String, u64, String)> {
        let db = self.db.get().await?;
        let row = db
            .query_opt(
                "SELECT case_id, size, name FROM items WHERE id = $1 AND deleted_at IS NULL",
                &[&item],
            )
            .await?
            .ok_or(Error::NotFound)?;
        Ok((row.get(0), row.get::<_, i64>(1) as u64, row.get(2)))
    }

    async fn make_preview(&self, item: &str) -> Result<()> {
        let (case, size, _) = self.live_item(item).await?;
        let scratch = Scratch::new()?;
        let source = self.materialize(item, size, &scratch).await?;
        let (preview, thumbnail) = (
            scratch.0.join("preview.mp4"),
            scratch.0.join("thumbnail.jpg"),
        );
        let (p, t) = (preview.clone(), thumbnail.clone());
        blocking(move || {
            ffmpeg::probe(&source)?;
            ffmpeg::preview(&source, &p, Limits::default())?;
            ffmpeg::thumbnail(&p, &t, Limits::default())
        })
        .await?;
        let mut digests = Vec::new();
        for (name, path) in [("preview.mp4", preview), ("thumbnail.jpg", thumbnail)] {
            let data = tokio::fs::read(path).await.map_err(io)?;
            digests.push(hex::encode(Sha256::digest(&data)));
            self.chunks
                .0
                .put(&derived_key(item, name), PutPayload::from(data))
                .await?;
        }
        let event = Event::PreviewMade {
            preview_sha256: digests.remove(0),
            thumbnail_sha256: digests.remove(0),
        };
        let mut db = self.db.get().await?;
        let mut log = self.ledger.writer(&db).await?;
        let tx = log.transaction(&mut db).await?;
        // Deleted while the preview was being made: it must not outlive the file.
        if tx
            .query_opt(
                "SELECT 1 FROM items WHERE id = $1 AND deleted_at IS NULL",
                &[&item],
            )
            .await?
            .is_none()
        {
            drop(log);
            return self.delete_derived(item).await;
        }
        log.record(
            &tx,
            Draft {
                actor: SERVICE.into(),
                case,
                item: Some(item.into()),
                event,
            },
        )
        .await?;
        log.commit(tx).await
    }

    pub async fn delete_derived(&self, item: &str) -> Result<()> {
        for name in ["preview.mp4", "thumbnail.jpg"] {
            match self.chunks.0.delete(&derived_key(item, name)).await {
                Ok(()) | Err(object_store::Error::NotFound { .. }) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    async fn detect(&self, item: &str, wanted: Wanted) -> Result<()> {
        let (_, size, _) = self.live_item(item).await?;
        let scratch = Scratch::new()?;
        let source = self.materialize(item, size, &scratch).await?;
        let regions = blocking(move || {
            let also = redact::Also {
                screens: wanted.screens,
                plates: wanted.plates.then(Plates::shipped).transpose()?,
            };
            redact::find_faces(
                &source,
                &Detector::new(detect::THRESHOLD, true)?,
                Some(&PersonDetector::shipped()?),
                &also,
                redact::Search::default(),
                Limits::default(),
            )
        })
        .await?;
        let db = self.db.get().await?;
        // Deleted while it was being searched: where people stood must not outlive the file. The
        // lock on the item makes a deletion that is under way either finish first or wait.
        db.execute(
            "INSERT INTO regions (item_id, found) SELECT id, $2 FROM items WHERE id = $1 AND deleted_at IS NULL FOR SHARE \
             ON CONFLICT (item_id) DO UPDATE SET found = $2",
            &[&item, &serde_json::to_string(&regions)?],
        )
        .await?;
        Ok(())
    }

    async fn write_out(&self, item: &str) -> Result<()> {
        let (_, size, _) = self.live_item(item).await?;
        let transcriber = self.transcriber.clone().ok_or(Error::Conflict(NO_MODEL))?;
        let scratch = Scratch::new()?;
        let source = self.materialize(item, size, &scratch).await?;
        // The model's program may write in this folder and nowhere else, so not beside the copy.
        let work = Scratch::new()?;
        let words =
            blocking(move || transcriber.words(&source, &work.0, Limits::default())).await?;
        let db = self.db.get().await?;
        // Deleted while it was being listened to: what was said must not outlive the file. The
        // lock on the item makes a deletion that is under way either finish first or wait.
        db.execute(
            "INSERT INTO transcripts (item_id, words) SELECT id, $2 FROM items WHERE id = $1 AND deleted_at IS NULL FOR SHARE \
             ON CONFLICT (item_id) DO UPDATE SET words = $2",
            &[&item, &serde_json::to_string(&words)?],
        )
        .await?;
        Ok(())
    }

    /// Makes the hidden copy from the areas a person saved, and records what it was made from.
    async fn render(&self, item: &str, who: &str) -> Result<String> {
        let (case, size, name) = self.live_item(item).await?;
        let db = self.db.get().await?;
        let saved: String = db
            .query_opt(
                "SELECT reviewed FROM regions WHERE item_id = $1 AND reviewed IS NOT NULL",
                &[&item],
            )
            .await?
            .ok_or(Error::Conflict("save the reviewed areas first"))?
            .get(0);
        drop(db);
        let regions: Regions = serde_json::from_str(&saved)?;
        let scratch = Scratch::new()?;
        let source = self.materialize(item, size, &scratch).await?;
        let output = scratch.0.join("hidden.mp4");
        let target = output.clone();
        let drawn = regions.clone();
        blocking(move || redact::render(&source, &target, &drawn, Limits::default())).await?;

        let id = crate::new_id();
        let mut file = tokio::fs::File::open(&output).await.map_err(io)?;
        let mut hashes = Vec::new();
        let mut total = 0u64;
        loop {
            let mut chunk = Vec::with_capacity(CHUNK as usize);
            (&mut file)
                .take(CHUNK)
                .read_to_end(&mut chunk)
                .await
                .map_err(io)?;
            if chunk.is_empty() {
                break;
            }
            total += chunk.len() as u64;
            hashes.push(leaf_hash(&chunk));
            self.chunks
                .put(&id, hashes.len() as u64 - 1, chunk.into())
                .await?;
        }

        let mut db = self.db.get().await?;
        let mut log = self.ledger.writer(&db).await?;
        let tx = log.transaction(&mut db).await?;
        // Access may have been taken away while the video was rendered.
        let row = tx
            .query_opt(
                "SELECT i.retain_until, i.root FROM items i JOIN members m ON m.case_id = i.case_id AND m.user_id = $2 \
                 WHERE i.id = $1 AND i.deleted_at IS NULL AND m.role IN ('lead', 'contributor')",
                &[&item, &who],
            )
            .await?
            .ok_or(Error::Forbidden)?;
        let (retain_until, source_root): (Option<String>, String) = (row.get(0), row.get(1));
        let stem = name.rsplit_once('.').map_or(name.as_str(), |(s, _)| s);
        let record = FileRecord {
            name: format!("{stem} ({}).mp4", taken_out(&regions)),
            media_type: "video/mp4".into(),
            size: total,
            chunk_size: CHUNK_SIZE,
            root: hex::encode(root_of(&hashes)),
        };
        tx.execute(
            "INSERT INTO items (id, case_id, name, media_type, size, chunk_size, root, source_item, created_at, retain_until) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
            &[&id, &case, &record.name, &record.media_type, &(total as i64), &(CHUNK_SIZE as i32), &record.root, &item, &now(), &retain_until],
        )
        .await?;
        for (idx, hash) in hashes.iter().enumerate() {
            tx.execute(
                "INSERT INTO chunks (item_id, idx, hash) VALUES ($1, $2, $3)",
                &[&id, &(idx as i64), &hash.as_slice()],
            )
            .await?;
        }
        let derived = Event::Derived {
            file: record,
            source_item: item.into(),
            source_root,
            regions_sha256: hex::encode(Sha256::digest(saved.as_bytes())),
        };
        let retention = Event::RetentionSet {
            policy: "as the original".into(),
            until: retain_until,
        };
        for event in [derived, retention] {
            log.record(
                &tx,
                Draft {
                    actor: who.into(),
                    case: case.clone(),
                    item: Some(id.clone()),
                    event,
                },
            )
            .await?;
        }
        log.commit(tx).await?;
        drop(log);
        drop(db);
        // The player needs a preview of the copy as well.
        self.make_preview(&id).await?;
        Ok(id)
    }
}

pub async fn detect(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(id): Path<String>,
    Query(wanted): Query<Wanted>,
) -> Result<(StatusCode, Json<Value>)> {
    let item = app.item(&who, &id, Action::Redact).await?;
    if item.deleted_at.is_some() {
        return Err(Error::NotFound);
    }
    let job = app.start_job(Kind::Detect(wanted), &id, &who.user).await?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "job": job }))))
}

pub async fn redact(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<Value>)> {
    app.item(&who, &id, Action::Redact).await?;
    let db = app.db.get().await?;
    if db
        .query_opt(
            "SELECT 1 FROM regions WHERE item_id = $1 AND reviewed IS NOT NULL",
            &[&id],
        )
        .await?
        .is_none()
    {
        return Err(Error::Conflict("save the reviewed areas first"));
    }
    drop(db);
    let job = app.start_job(Kind::Render, &id, &who.user).await?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "job": job }))))
}

const NO_MODEL: &str = "this service has no speech model";

pub async fn transcribe(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<Value>)> {
    let item = app.item(&who, &id, Action::Redact).await?;
    if item.deleted_at.is_some() {
        return Err(Error::NotFound);
    }
    if app.transcriber.is_none() {
        return Err(Error::Conflict(NO_MODEL));
    }
    let job = app.start_job(Kind::Transcribe, &id, &who.user).await?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "job": job }))))
}

/// What was said, and what in it is suggested for taking out. It is the content of the
/// evidence, so reading it is recorded.
pub async fn transcript(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    let item = app.item(&who, &id, Action::ViewContent).await?;
    if item.deleted_at.is_some() {
        return Err(Error::NotFound);
    }
    let db = app.db.get().await?;
    let row = db
        .query_opt("SELECT words FROM transcripts WHERE item_id = $1", &[&id])
        .await?;
    drop(db);
    let words: Option<Vec<Word>> = match row {
        Some(row) => Some(serde_json::from_str(row.get(0))?),
        None => None,
    };
    let suggestions = words.as_deref().map(speech::suggest).unwrap_or_default();
    if words.is_some() {
        app.record_view(&who, &item.case, Some(&id), "transcript")
            .await?;
    }
    Ok(Json(json!({
        "available": app.transcriber.is_some(),
        "words": words,
        "suggestions": suggestions,
        "pad": [speech::PAD_BEFORE, speech::PAD_AFTER],
        "jobs": app.job_list(&id).await?,
    })))
}

/// What the detector found and what a person saved. Reading them says where people stood,
/// so it is recorded like any other read.
pub async fn regions(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    let item = app.item(&who, &id, Action::ViewContent).await?;
    if item.deleted_at.is_some() {
        return Err(Error::NotFound);
    }
    app.record_view(&who, &item.case, Some(&id), "areas")
        .await?;
    let db = app.db.get().await?;
    let row = db
        .query_opt(
            "SELECT found, reviewed FROM regions WHERE item_id = $1",
            &[&id],
        )
        .await?;
    let parse = |i: usize| -> Option<Regions> {
        serde_json::from_str(&row.as_ref()?.get::<_, Option<String>>(i)?).ok()
    };
    drop(db);
    Ok(Json(
        json!({ "found": parse(0), "reviewed": parse(1), "jobs": app.job_list(&id).await? }),
    ))
}

/// The state of the work on an item. Nothing of the video, so asking is not recorded.
pub async fn jobs(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(id): Path<String>,
) -> Result<Json<Vec<Value>>> {
    app.item(&who, &id, Action::ViewContent).await?;
    Ok(Json(app.job_list(&id).await?))
}

impl App {
    async fn job_list(&self, item: &str) -> Result<Vec<Value>> {
        let db = self.db.get().await?;
        let query = "SELECT id, kind, status, error, result_item FROM jobs WHERE item_id = $1 ORDER BY created_at, id";
        let rows = db.query(query, &[&item]).await?;
        Ok(rows
            .iter()
            .map(|j| {
                json!({ "id": j.get::<_, String>(0), "kind": j.get::<_, String>(1), "status": j.get::<_, String>(2),
                        "error": j.get::<_, Option<String>>(3), "result_item": j.get::<_, Option<String>>(4) })
            })
            .collect())
    }
}

/// The reviewed areas of a long video are larger than the usual limit of a request.
const MOST_AREAS: usize = 32 << 20;

pub async fn save_regions(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(id): Path<String>,
    body: Body,
) -> Result<StatusCode> {
    // Who may do this is settled before any of the body is taken in.
    let item = app.item(&who, &id, Action::Redact).await?;
    let body = axum::body::to_bytes(body, MOST_AREAS)
        .await
        .map_err(|_| Error::TooLarge)?;
    let regions: Regions = serde_json::from_slice(&body)
        .map_err(|_| Error::BadRequest("the areas are not as expected"))?;
    regions.check().map_err(Error::BadRequest)?;
    let text = serde_json::to_string(&regions)?;
    let sha256 = hex::encode(Sha256::digest(text.as_bytes()));
    let mut db = app.db.get().await?;
    let mut log = app.ledger.writer(&db).await?;
    let tx = log.transaction(&mut db).await?;
    let kept = tx
        .execute(
            "INSERT INTO regions (item_id, reviewed) SELECT id, $2 FROM items WHERE id = $1 AND deleted_at IS NULL \
             ON CONFLICT (item_id) DO UPDATE SET reviewed = $2",
            &[&id, &text],
        )
        .await?;
    if kept == 0 {
        return Err(Error::NotFound);
    }
    let event = Event::RegionsSaved { sha256 };
    log.record(
        &tx,
        Draft {
            actor: who.user.clone(),
            case: item.case,
            item: Some(id),
            event,
        },
    )
    .await?;
    log.commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The preview or thumbnail, only if it is the one the log recorded, and the case of the item.
async fn derived(app: &App, who: &Principal, id: &str, name: &str) -> Result<(String, Vec<u8>)> {
    let item = app.item(who, id, Action::ViewContent).await?;
    if item.deleted_at.is_some() {
        return Err(Error::NotFound);
    }
    let db = app.db.get().await?;
    let rows = db
        .query(
            "SELECT data FROM log WHERE subject = $1 ORDER BY seq DESC",
            &[&id],
        )
        .await?;
    let (preview, thumbnail) = rows
        .iter()
        .find_map(|r| match Entry::decode(r.get(0))?.event {
            Event::PreviewMade {
                preview_sha256,
                thumbnail_sha256,
            } => Some((preview_sha256, thumbnail_sha256)),
            _ => None,
        })
        .ok_or(Error::NotFound)?;
    drop(db);
    let (expected, what) = match name {
        "preview.mp4" => (preview, "preview"),
        _ => (thumbnail, "thumbnail"),
    };
    let data = app
        .chunks
        .0
        .get(&derived_key(id, name))
        .await?
        .bytes()
        .await?;
    if hex::encode(Sha256::digest(&data)) != expected {
        return Err(Error::Integrity(format!("the {what} of {id} was changed")));
    }
    Ok((item.case, data.to_vec()))
}

async fn show(
    app: &App,
    who: &Principal,
    id: &str,
    name: &str,
    what: &str,
    media: &'static str,
) -> Result<Response> {
    let (case, data) = derived(app, who, id, name).await?;
    app.record_view(who, &case, Some(id), what).await?;
    Ok((
        [
            (header::CONTENT_TYPE, media),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        data,
    )
        .into_response())
}

pub async fn preview(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(id): Path<String>,
) -> Result<Response> {
    show(&app, &who, &id, "preview.mp4", "preview", "video/mp4").await
}

pub async fn thumbnail(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(id): Path<String>,
) -> Result<Response> {
    show(&app, &who, &id, "thumbnail.jpg", "thumbnail", "image/jpeg").await
}

/// Points of the loudness curve.
const PEAKS: usize = 1200;

/// How loud the preview is along its length. It says when people spoke, so it is recorded.
pub async fn waveform(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    let (case, data) = derived(&app, &who, &id, "preview.mp4").await?;
    let scratch = Scratch::new()?;
    let source = scratch.0.join("preview.mp4");
    tokio::fs::write(&source, data).await.map_err(io)?;
    let (seconds, peaks) =
        blocking(move || redact::peaks(&source, PEAKS, Limits::default())).await?;
    app.record_view(&who, &case, Some(&id), "sound").await?;
    Ok(Json(json!({ "seconds": seconds, "peaks": peaks })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use custody_video::track::{Span, Track};
    use custody_video::Rect;

    #[test]
    fn the_name_of_a_copy_says_what_was_taken_out() {
        let track = |kind, on| Track {
            id: 1,
            on,
            keys: vec![custody_video::track::Key {
                t: 0.0,
                rect: Rect {
                    x: 0.1,
                    y: 0.1,
                    w: 0.1,
                    h: 0.1,
                },
            }],
            person: false,
            kind,
        };
        let sound = vec![Span {
            from: 0.0,
            to: 1.0,
            beep: false,
        }];
        let named = |tracks, sound| taken_out(&Regions { tracks, sound });
        assert_eq!(named(vec![], vec![]), "faces hidden");
        assert_eq!(named(vec![], sound.clone()), "sound removed");
        assert_eq!(
            named(vec![track(Area::Plate, true)], vec![]),
            "plates hidden"
        );
        assert_eq!(
            named(
                vec![track(Area::Face, true), track(Area::Plate, false)],
                sound.clone()
            ),
            "faces and sound hidden"
        );
        assert_eq!(
            named(
                vec![
                    track(Area::Face, true),
                    track(Area::Screen, true),
                    track(Area::Plate, true)
                ],
                vec![]
            ),
            "faces, screens and plates hidden"
        );
    }
}
