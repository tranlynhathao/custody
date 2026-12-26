//! Fills the database of a service that has been started once with a large case and a long log,
//! through the service's own log writer, for `bench/load`.
//!
//!     seed DATABASE_URL DATA_DIR STORE_DIR ITEMS LINES
//!
//! Case `big` gets ITEMS items, each with a small file in the store; the log is then filled to
//! LINES lines with reads of them.

use anyhow::{Context, Result};
use custody_core::content::CHUNK_SIZE;
use custody_core::entry::{Event, FileRecord};
use custody_core::merkle::leaf_hash;
use custody_core::note::NoteSigner;
use custody_server::auth::{Auth, DevIssuer};
use custody_server::ledger::{now, Draft};
use custody_server::retention::Retention;
use custody_server::store::root_of;
use custody_server::{App, Config};
use object_store::{local::LocalFileSystem, path::Path, ObjectStore, PutPayload};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;

/// Lines of the log written in one transaction.
const BATCH: usize = 2000;

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [database_url, data, store, items, lines] = args.as_slice() else {
        anyhow::bail!("seed DATABASE_URL DATA_DIR STORE_DIR ITEMS LINES");
    };
    let data = PathBuf::from(data);
    let (items, lines): (usize, u64) = (items.parse()?, lines.parse()?);
    let key = std::fs::read_to_string(data.join("log.key")).context("start the service once")?;
    let key: [u8; 32] = hex::decode(key.trim())?
        .try_into()
        .ok()
        .context("the key")?;
    let app = App::new(Config {
        database_url: database_url.clone(),
        store: Arc::new(LocalFileSystem::new_with_prefix(store)?),
        auth: Auth::with_keys(
            DevIssuer::ISSUER,
            DevIssuer::AUDIENCE,
            DevIssuer { seed: [0; 32] }.jwks(),
        ),
        signer: NoteSigner::new("custody.example/log", key)?,
        anchor: Some(data.join("checkpoint")),
        accept_missing_checkpoint: false,
        retention: Retention::default(),
        max_upload: 1 << 30,
        witnesses: Vec::new(),
        witness_quorum: None,
        transcriber: None,
        cameras: Vec::new(),
        tpm_makers: Vec::new(),
    })
    .await?;

    let mut db = app.db.get().await?;
    let draft = |case: &str, item: Option<&str>, actor: &str, event| Draft {
        actor: actor.into(),
        case: case.into(),
        item: item.map(Into::into),
        event,
    };

    // The case and its members.
    let mut log = app.ledger.writer(&db).await?;
    let tx = log.transaction(&mut db).await?;
    tx.execute(
        "INSERT INTO cases (id, kind, title) VALUES ('big', 'evidentiary', 'A very large case')",
        &[],
    )
    .await?;
    log.record(
        &tx,
        draft(
            "big",
            None,
            "olga",
            Event::CaseOpened {
                kind: "evidentiary".into(),
                title: "A very large case".into(),
            },
        ),
    )
    .await?;
    // Everyone who reads below is let in first, or the log would show reads nobody allowed.
    for (user, role) in [("olga", "lead"), ("sam", "viewer"), ("tess", "viewer")] {
        tx.execute(
            "INSERT INTO members (case_id, user_id, role) VALUES ('big', $1, $2)",
            &[&user, &role],
        )
        .await?;
        let granted = Event::AccessGranted {
            user: user.into(),
            role: role.into(),
        };
        log.record(&tx, draft("big", None, "olga", granted)).await?;
    }
    log.commit(tx).await?;
    drop(log);

    let mut ids = Vec::with_capacity(items);
    for batch in (0..items).collect::<Vec<_>>().chunks(BATCH / 2) {
        let mut log = app.ledger.writer(&db).await?;
        let tx = log.transaction(&mut db).await?;
        for &n in batch {
            let id = format!("{n:032x}");
            let content = format!("item {n}\n").into_bytes();
            let hash = leaf_hash(&content);
            let file = FileRecord {
                name: format!("clip-{n:05}.mp4"),
                media_type: "video/mp4".into(),
                size: content.len() as u64,
                chunk_size: CHUNK_SIZE,
                root: hex::encode(root_of(&[hash])),
            };
            app.chunks.put(&id, 0, content.into()).await?;
            tx.execute(
                "INSERT INTO chunks (item_id, idx, hash) VALUES ($1, 0, $2)",
                &[&id, &hash.as_slice()],
            )
            .await?;
            tx.execute(
                "INSERT INTO items (id, case_id, name, media_type, size, chunk_size, root, created_at) \
                 VALUES ($1, 'big', $2, 'video/mp4', $3, $4, $5, $6)",
                &[&id, &file.name, &(file.size as i64), &(CHUNK_SIZE as i32), &file.root, &now()],
            )
            .await?;
            let received = Event::Received {
                file,
                capture: None,
            };
            log.record(&tx, draft("big", Some(&id), "olga", received))
                .await?;
            // A thumbnail each, as every video that has been processed has one.
            let picture = b"not a picture".to_vec();
            let digest = hex::encode(Sha256::digest(&picture));
            let path = Path::from(format!("derived/{id}/thumbnail.jpg"));
            app.chunks.0.put(&path, PutPayload::from(picture)).await?;
            let made = Event::PreviewMade {
                preview_sha256: digest.clone(),
                thumbnail_sha256: digest,
            };
            log.record(&tx, draft("big", Some(&id), "service", made))
                .await?;
            ids.push(id);
        }
        log.commit(tx).await?;
    }

    // Reads, as a case that has been worked on for a long time has them.
    let mut n = 0usize;
    loop {
        let mut log = app.ledger.writer(&db).await?;
        let left = lines.saturating_sub(log.tree().len());
        if left == 0 {
            break;
        }
        let tx = log.transaction(&mut db).await?;
        for _ in 0..left.min(BATCH as u64) {
            let item = &ids[n % ids.len()];
            let who = ["olga", "sam", "tess"][n % 3];
            let viewed = Event::Viewed {
                what: "preview".into(),
            };
            log.record(&tx, draft("big", Some(item), who, viewed))
                .await?;
            n += 1;
        }
        log.commit(tx).await?;
    }
    let log = app.ledger.writer(&db).await?;
    println!("{} lines", log.tree().len());
    Ok(())
}
