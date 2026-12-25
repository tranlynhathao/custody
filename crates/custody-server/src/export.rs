//! Bundles: made at the moment of export, so that every history ends with that export.

use crate::auth::Principal;
use crate::error::{Error, Result};
use crate::ledger::{Draft, Writer};
use crate::policy::Action;
use crate::shared;
use crate::store::CHUNK;
use crate::App;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::Bytes;
use custody_core::bundle::{
    encode_proof, Bundle, BundleEntry, BundleItem, Consistency, Scope, FORMAT,
};
use custody_core::entry::Event;
use futures::stream::{self, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio_postgres::Client;

#[derive(Deserialize)]
pub struct Request {
    items: Vec<String>,
    recipient: String,
    #[serde(default = "yes")]
    include_content: bool,
    /// Sizes of checkpoints the recipient already holds.
    #[serde(default)]
    since: Vec<u64>,
}

fn yes() -> bool {
    true
}

async fn entries(
    db: &Client,
    log: &Writer<'_>,
    subject: &str,
    first_only: bool,
    into: &mut BTreeMap<u64, BundleEntry>,
) -> Result<()> {
    let limit: i64 = if first_only { 1 } else { i64::MAX };
    let size = log.tree().len();
    for row in db
        .query(
            "SELECT seq, data FROM log WHERE subject = $1 ORDER BY seq LIMIT $2",
            &[&subject, &limit],
        )
        .await?
    {
        let seq = row.get::<_, i64>(0) as u64;
        let proof = log
            .tree()
            .inclusion_proof(seq, size)
            .ok_or_else(|| Error::Integrity(format!("log row {seq} is beyond the tree")))?;
        into.insert(
            seq,
            BundleEntry {
                index: seq,
                data: row.get(1),
                proof: encode_proof(&proof),
            },
        );
    }
    Ok(())
}

pub async fn create(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(case): Path<String>,
    Json(request): Json<Request>,
) -> Result<Json<Value>> {
    app.authorize(&who, &case, None, Action::Export).await?;
    if request.items.is_empty()
        || request.items.len() > 100
        || request.recipient.is_empty()
        || request.recipient.len() > 200
    {
        return Err(Error::BadRequest(
            "an export needs 1 to 100 items and a recipient",
        ));
    }
    let mut ids = request.items.clone();
    ids.sort();
    ids.dedup();
    let export_id = crate::new_id();
    let mut turn = app.witnesses.turn().await;
    let mut held = app.db.get().await?;
    let others = shared::hold(&mut held, shared::WITNESSES).await?;
    let mut db = app.db.get().await?;
    let mut log = app.ledger.writer(&db).await?;
    let tx = log.transaction(&mut db).await?;
    let mut sources = Vec::new();
    let mut items = Vec::new();
    for id in &ids {
        let row = tx
            .query_opt(
                "SELECT source_item, deleted_at FROM items WHERE id = $1 AND case_id = $2",
                &[id, &case],
            )
            .await?
            .ok_or(Error::NotFound)?;
        sources.extend(row.get::<_, Option<String>>(0));
        let deleted = row.get::<_, Option<String>>(1).is_some();
        let path = (request.include_content && !deleted).then(|| format!("content/{id}"));
        items.push(BundleItem {
            item: id.clone(),
            path,
            links: tx
                .query(
                    "SELECT note FROM links WHERE upload_id = $1 ORDER BY seq",
                    &[id],
                )
                .await?
                .iter()
                .map(|r| r.get(0))
                .collect(),
        });
        let event = Event::Exported {
            export_id: export_id.clone(),
            recipient: request.recipient.clone(),
        };
        log.record(
            &tx,
            Draft {
                actor: who.user.clone(),
                case: case.clone(),
                item: Some(id.clone()),
                event,
            },
        )
        .await?;
    }
    log.commit(tx).await?;

    let mut lines = BTreeMap::new();
    for id in &ids {
        entries(&db, &log, id, false, &mut lines).await?;
    }
    // A blurred copy points at its original; the original's first entry lets the reader check that.
    for source in sources.iter().filter(|s| !ids.contains(s)) {
        entries(&db, &log, source, true, &mut lines).await?;
    }
    let size = log.tree().len();
    let consistency = request
        .since
        .iter()
        .take(8)
        .filter_map(|&old| {
            Some(Consistency {
                old_size: old,
                proof: encode_proof(&log.tree().consistency_proof(old, size)?),
            })
        })
        .collect();
    let note = log.checkpoint();
    drop(log);
    // What leaves for a court carries the signatures of others, over every line in it.
    let checkpoint =
        turn.sign_by_quorum(&app.ledger, &note, size)
            .await
            .ok_or(Error::Unavailable(
                "too few witnesses have signed the log: nothing was handed out",
            ))?;
    drop((others, turn));
    let bundle = Bundle {
        format: FORMAT.into(),
        scope: Scope::Export {
            export_id: export_id.clone(),
        },
        log_key: app.ledger.verifier().encode(),
        checkpoint,
        entries: lines.into_values().collect(),
        items,
        consistency,
    };
    db.execute(
        "INSERT INTO exports (id, case_id, actor, bundle) VALUES ($1, $2, $3, $4)",
        &[
            &export_id,
            &case,
            &who.user,
            &serde_json::to_string(&bundle)?,
        ],
    )
    .await?;
    Ok(Json(json!({ "export_id": export_id, "bundle": bundle })))
}

fn tar_header(path: &str, size: u64) -> Result<Bytes> {
    let mut header = tar::Header::new_ustar();
    header.set_path(path).map_err(|e| anyhow::anyhow!(e))?;
    header.set_size(size);
    header.set_mode(0o644);
    header.set_cksum();
    Ok(Bytes::copy_from_slice(header.as_bytes()))
}

fn padding(size: u64) -> Bytes {
    Bytes::from(vec![0; ((512 - size % 512) % 512) as usize])
}

/// The bundle as a tar archive, streamed; `custody verify` reads the unpacked directory.
pub async fn download(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(id): Path<String>,
) -> Result<Response> {
    let db = app.db.get().await?;
    let row = db
        .query_opt(
            "SELECT case_id, bundle FROM exports WHERE id = $1 AND actor = $2",
            &[&id, &who.user],
        )
        .await?
        .ok_or(Error::NotFound)?;
    let (case, text): (String, String) = (row.get(0), row.get(1));
    app.authorize(&who, &case, None, Action::Export).await?;
    let bundle: Bundle = serde_json::from_str(&text)?;
    let manifest = Bytes::from(text);
    let len = manifest.len() as u64;
    let mut parts = vec![stream::iter([
        Ok(tar_header("bundle.json", len)?),
        Ok(manifest),
        Ok(padding(len)),
    ])
    .boxed()];
    for item in bundle.items.iter().filter(|i| i.path.is_some()) {
        let row = db
            .query_one(
                "SELECT size, deleted_at FROM items WHERE id = $1",
                &[&item.item],
            )
            .await?;
        if row.get::<_, Option<String>>(1).is_some() {
            return Err(Error::Conflict(
                "an item was deleted after this export was made",
            ));
        }
        let size = row.get::<_, i64>(0) as u64;
        app.record_view(&who, &case, Some(&item.item), "export bundle")
            .await?;
        let hashes = app.checked_hashes(&item.item).await?;
        debug_assert_eq!(hashes.len() as u64, size.div_ceil(CHUNK));
        let header = tar_header(&format!("content/{}", item.item), size)?;
        parts.push(stream::iter([Ok(header)]).boxed());
        parts.push(app.chunks.read(item.item.clone(), hashes, 0, size).boxed());
        parts.push(stream::iter([Ok(padding(size))]).boxed());
    }
    parts.push(stream::iter([Ok(Bytes::from(vec![0; 1024]))]).boxed());
    let body = Body::from_stream(stream::iter(parts).flatten());
    let disposition = format!("attachment; filename=\"custody-{id}.tar\"");
    Ok((
        [
            (header::CONTENT_TYPE, "application/x-tar".to_string()),
            (header::CONTENT_DISPOSITION, disposition),
        ],
        body,
    )
        .into_response())
}

pub async fn checkpoint(State(app): State<Arc<App>>, _who: Principal) -> Result<String> {
    app.show_witnesses().await
}

#[derive(Deserialize)]
pub struct From {
    from: u64,
    /// The size the reader holds; the newest when absent.
    to: Option<u64>,
}

pub async fn consistency(
    State(app): State<Arc<App>>,
    _who: Principal,
    Query(q): Query<From>,
) -> Result<Json<Value>> {
    let checkpoint = app.show_witnesses().await?;
    let size = custody_core::note::Checkpoint::open(&checkpoint, &app.ledger.verifier())
        .map_err(anyhow::Error::from)?
        .size;
    // A reader checks against a checkpoint it already has, and the log may have grown since.
    let to = q.to.unwrap_or(size);
    if q.from > to || to > size {
        return Err(Error::BadRequest("no such tree size"));
    }
    let proof = app.ledger.consistency_proof(q.from, to).await;
    Ok(Json(
        json!({ "old_size": q.from, "proof": encode_proof(&proof), "checkpoint": checkpoint }),
    ))
}

/// The whole log, for an auditor.
pub async fn full_log(State(app): State<Arc<App>>, who: Principal) -> Result<Json<Bundle>> {
    if !crate::policy::allows(&who.roles, None, Action::ReadLog) {
        return Err(Error::Forbidden);
    }
    app.record_view(&who, "", None, "log").await?;
    let mut turn = app.witnesses.turn().await;
    let mut held = app.db.get().await?;
    let _others = shared::hold(&mut held, shared::WITNESSES).await?;
    let db = app.db.get().await?;
    let log = app.ledger.writer(&db).await?;
    let rows = db
        .query("SELECT seq, data FROM log ORDER BY seq", &[])
        .await?;
    let (note, size) = (log.checkpoint(), log.tree().len());
    drop(log);
    Ok(Json(Bundle {
        format: FORMAT.into(),
        scope: Scope::Log,
        log_key: app.ledger.verifier().encode(),
        checkpoint: turn.sign(&app.ledger, &note, size).await.0,
        entries: rows
            .iter()
            .map(|r| BundleEntry {
                index: r.get::<_, i64>(0) as u64,
                data: r.get(1),
                proof: vec![],
            })
            .collect(),
        items: vec![],
        consistency: vec![],
    }))
}

/// The key that checkpoints are signed with. A careful reader gets it from somewhere else too.
pub async fn key(State(app): State<Arc<App>>, _who: Principal) -> Json<Value> {
    Json(json!({ "key": app.ledger.verifier().encode() }))
}
