//! The custody service.

pub mod api;
pub mod auth;
mod cameras;
pub mod error;
pub mod export;
pub mod keeping;
pub mod ledger;
pub mod media;
pub mod policy;
pub mod recording;
pub mod retention;
pub mod shared;
pub mod store;
pub mod upload;
pub mod web;
pub mod witness;

use crate::api::{Item, ITEM_COLUMNS};
use crate::auth::{Auth, Principal};
use crate::error::{Error, Result};
use crate::ledger::{Draft, Ledger};
use crate::policy::{Action, CaseRole};
use crate::retention::Retention;
use crate::store::{root_of, Chunks};
use crate::witness::Witnesses;
use anyhow::Context;
use axum::extract::DefaultBodyLimit;
use axum::routing::{get, post, put};
use axum::Router;
use custody_core::entry::Event;
use custody_core::merkle::Hash;
use custody_core::note::NoteSigner;
use object_store::ObjectStore;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio_postgres::GenericClient;

pub struct Config {
    pub database_url: String,
    pub store: Arc<dyn ObjectStore>,
    pub auth: Auth,
    pub signer: NoteSigner,
    /// Where the last checkpoint is kept, apart from the database.
    pub anchor: Option<PathBuf>,
    /// Start although the log has entries and the saved checkpoint is gone.
    pub accept_missing_checkpoint: bool,
    pub retention: Retention,
    pub max_upload: u64,
    /// Address and verifier key of each witness that cosigns checkpoints.
    pub witnesses: Vec<(String, String)>,
    /// How many of them must have signed what is exported; all when absent.
    pub witness_quorum: Option<usize>,
    /// Verifier keys of the cameras whose signed recordings are accepted.
    pub cameras: Vec<String>,
    /// Certificates (DER) of the TPM makers whose cameras may be enrolled.
    pub tpm_makers: Vec<Vec<u8>>,
    /// The speech model that writes out what is said, when there is one.
    pub transcriber: Option<custody_video::speech::Transcriber>,
}

pub struct App {
    pub db: deadpool_postgres::Pool,
    pub chunks: Chunks,
    pub auth: Auth,
    pub ledger: Ledger,
    pub retention: Retention,
    pub max_upload: u64,
    pub witnesses: Witnesses,
    pub cameras: Vec<String>,
    pub tpm_makers: Vec<Vec<u8>>,
    pub transcriber: Option<custody_video::speech::Transcriber>,
    uploading: Mutex<HashSet<String>>,
    /// The name of this process among those sharing the database.
    pub instance: String,
    /// Held open for as long as this instance lives.
    _alive: deadpool_postgres::ClientWrapper,
    /// Video work is heavy: one job at a time.
    pub media: tokio::sync::Semaphore,
}

pub fn new_id() -> String {
    hex::encode(rand::random::<[u8; 16]>())
}

pub struct UploadLock<'a> {
    app: &'a App,
    id: String,
}

impl Drop for UploadLock<'_> {
    fn drop(&mut self) {
        self.app
            .uploading
            .lock()
            .expect("no panic while held")
            .remove(&self.id);
    }
}

impl App {
    pub async fn new(config: Config) -> anyhow::Result<Arc<App>> {
        let pg: tokio_postgres::Config = config.database_url.parse().context("database url")?;
        let manager = deadpool_postgres::Manager::new(pg, tokio_postgres::NoTls);
        let db = deadpool_postgres::Pool::builder(manager)
            .max_size(16)
            // A request that cannot have a connection fails; it does not wait for ever.
            .wait_timeout(Some(std::time::Duration::from_secs(30)))
            .runtime(deadpool_postgres::Runtime::Tokio1)
            .build()?;
        let mut client = db.get().await.context("connect to the database")?;
        let tables = shared::hold(&mut client, shared::SCHEMA).await?;
        tables
            .batch_execute(include_str!("schema.sql"))
            .await
            .context("create the schema")?;
        tables.commit().await?;
        let ledger = Ledger::open(
            &client,
            config.signer,
            config.anchor,
            config.accept_missing_checkpoint,
        )
        .await?;
        drop(client);
        let instance = new_id();
        let alive = shared::announce(db.get().await?, &instance).await?;
        let app = Arc::new(App {
            instance,
            _alive: alive,
            db,
            chunks: Chunks(config.store),
            auth: config.auth,
            ledger,
            retention: config.retention,
            max_upload: config.max_upload,
            witnesses: Witnesses::new(&config.witnesses, config.witness_quorum)?,
            cameras: config.cameras,
            tpm_makers: config.tpm_makers,
            transcriber: config.transcriber,
            uploading: Mutex::default(),
            media: tokio::sync::Semaphore::new(1),
        });
        // Jobs of instances that died will not finish.
        app.fail_abandoned_jobs().await?;
        app.purge_unfinished()
            .await
            .map_err(anyhow::Error::new)
            .context("finish deletions")?;
        Ok(app)
    }

    /// Now and then, fails the jobs of instances that have died.
    pub async fn keep_house(self: Arc<Self>, every: std::time::Duration) {
        loop {
            tokio::time::sleep(every).await;
            if let Err(e) = self.fail_abandoned_jobs().await {
                tracing::error!("cannot check for abandoned jobs: {e}");
            }
        }
    }

    /// Shows the witnesses the newest tree now and then, so that little of the log is ever
    /// known to this service alone.
    pub async fn keep_witnessed(self: Arc<Self>, every: std::time::Duration) {
        if self.witnesses.is_empty() {
            return;
        }
        loop {
            if let Err(e) = self.show_witnesses().await {
                tracing::error!("cannot show the witnesses the log: {e}");
            }
            tokio::time::sleep(every).await;
        }
    }

    /// The newest checkpoint, with every cosignature that can be had.
    pub async fn show_witnesses(&self) -> Result<String> {
        let mut turn = self.witnesses.turn().await;
        let mut held = self.db.get().await?;
        let _others = shared::hold(&mut held, shared::WITNESSES).await?;
        let (note, size) = self.checkpoint_now().await?;
        Ok(turn.sign(&self.ledger, &note, size).await.0)
    }

    async fn checkpoint_now(&self) -> Result<(String, u64)> {
        let db = self.db.get().await?;
        let log = self.ledger.writer(&db).await?;
        Ok((log.checkpoint(), log.tree().len()))
    }

    pub fn lock_upload(&self, id: &str) -> Result<UploadLock<'_>> {
        if !self
            .uploading
            .lock()
            .expect("no panic while held")
            .insert(id.to_string())
        {
            return Err(Error::Locked);
        }
        Ok(UploadLock {
            app: self,
            id: id.to_string(),
        })
    }

    /// Checks the policy for a case. A refusal is recorded, and someone who is not a member
    /// is told that there is no such case.
    pub async fn authorize(
        &self,
        who: &Principal,
        case: &str,
        item: Option<&str>,
        action: Action,
    ) -> Result<Option<CaseRole>> {
        let db = self.db.get().await?;
        let row = db
            .query_opt(
                "SELECT m.role FROM cases c LEFT JOIN members m ON m.case_id = c.id AND m.user_id = $2 WHERE c.id = $1",
                &[&case, &who.user],
            )
            .await?
            .ok_or(Error::NotFound)?;
        drop(db);
        let role = row
            .get::<_, Option<String>>(0)
            .as_deref()
            .and_then(CaseRole::parse);
        if policy::allows(&who.roles, role, action) {
            return Ok(role);
        }
        self.record(
            &who.user,
            case,
            item,
            Event::Denied {
                what: format!("{action:?}"),
            },
        )
        .await?;
        Err(if policy::allows(&who.roles, role, Action::ViewCase) {
            Error::Forbidden
        } else {
            Error::NotFound
        })
    }

    /// An item, after checking that the caller may do `action` in its case.
    pub async fn item(&self, who: &Principal, id: &str, action: Action) -> Result<Item> {
        let db = self.db.get().await?;
        let row = db
            .query_opt(
                &format!("SELECT {ITEM_COLUMNS} FROM items WHERE id = $1"),
                &[&id],
            )
            .await?;
        drop(db);
        let item = Item::from_row(&row.ok_or(Error::NotFound)?);
        self.authorize(who, &item.case, Some(id), action).await?;
        Ok(item)
    }

    pub async fn record(
        &self,
        actor: &str,
        case: &str,
        item: Option<&str>,
        event: Event,
    ) -> Result<()> {
        let mut db = self.db.get().await?;
        let mut log = self.ledger.writer(&db).await?;
        let tx = log.transaction(&mut db).await?;
        let draft = Draft {
            actor: actor.into(),
            case: case.into(),
            item: item.map(Into::into),
            event,
        };
        log.record(&tx, draft).await?;
        log.commit(tx).await
    }

    /// Called before the data is sent: a read that cannot be recorded does not happen.
    pub async fn record_view(
        &self,
        who: &Principal,
        case: &str,
        item: Option<&str>,
        what: &str,
    ) -> Result<()> {
        self.record(&who.user, case, item, Event::Viewed { what: what.into() })
            .await
    }

    pub async fn chunk_hashes(&self, db: &impl GenericClient, item: &str) -> Result<Vec<Hash>> {
        let rows = db
            .query(
                "SELECT idx, hash FROM chunks WHERE item_id = $1 ORDER BY idx",
                &[&item],
            )
            .await?;
        rows.iter()
            .enumerate()
            .map(|(i, r)| {
                let hash: Hash = r
                    .get::<_, Vec<u8>>(1)
                    .try_into()
                    .map_err(|_| Error::Integrity(format!("bad hash for {item}")))?;
                (r.get::<_, i64>(0) == i as i64)
                    .then_some(hash)
                    .ok_or_else(|| Error::Integrity(format!("chunk {i} of {item} is not listed")))
            })
            .collect()
    }

    /// Chunk hashes that reproduce the root written in the log when the item was received.
    pub async fn checked_hashes(&self, item: &str) -> Result<Vec<Hash>> {
        let db = self.db.get().await?;
        let row = db
            .query_opt(
                "SELECT data FROM log WHERE subject = $1 ORDER BY seq LIMIT 1",
                &[&item],
            )
            .await?;
        let recorded = row
            .and_then(|r| custody_core::entry::Entry::decode(r.get(0)))
            .and_then(|e| match e.event {
                Event::Received { file, .. } | Event::Derived { file, .. } => Some(file.root),
                _ => None,
            })
            .ok_or_else(|| Error::Integrity(format!("the log has no record of {item}")))?;
        let hashes = self.chunk_hashes(&**db, item).await?;
        if hex::encode(root_of(&hashes)) != recorded {
            return Err(Error::Integrity(format!(
                "the chunk list of {item} does not match the log"
            )));
        }
        Ok(hashes)
    }
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/health", get(|| async { "ok" }))
        .merge(web::routes())
        .route("/api/me", get(api::me))
        .route("/api/log/key", get(export::key))
        .route("/api/items/{id}/jobs", get(media::jobs))
        .route("/api/cases", get(api::cases).post(api::open_case))
        .route("/api/cases/{id}", get(api::case))
        .route(
            "/api/cases/{id}/members/{user}",
            put(api::grant).delete(api::revoke),
        )
        .route("/api/cases/{id}/exports", post(export::create))
        .route("/api/exports/{id}/bundle.tar", get(export::download))
        .route(
            "/api/cases/{id}/hold",
            put(keeping::hold_case).delete(keeping::release_case),
        )
        .route("/api/items/{id}", get(api::item).delete(keeping::delete))
        .route(
            "/api/items/{id}/hold",
            put(keeping::hold_item).delete(keeping::release_item),
        )
        .route("/api/items/{id}/retention", put(keeping::set_retention))
        .route("/api/retention/due", get(keeping::due))
        .route("/api/items/{id}/detect", post(media::detect))
        .route(
            "/api/items/{id}/regions",
            get(media::regions).put(media::save_regions),
        )
        .route("/api/items/{id}/redactions", post(media::redact))
        .route(
            "/api/items/{id}/transcript",
            get(media::transcript).post(media::transcribe),
        )
        .route("/api/items/{id}/preview", get(media::preview))
        .route("/api/items/{id}/thumbnail", get(media::thumbnail))
        .route("/api/items/{id}/waveform", get(media::waveform))
        .route("/api/items/{id}/content", get(api::content))
        .route(
            "/api/cases/{case}/recordings/{recording}/{seq}",
            // The size of one second is bounded where it is read, after access is checked.
            put(recording::second).layer(DefaultBodyLimit::disable()),
        )
        .route("/api/cameras/challenge", post(cameras::challenge))
        .route("/api/cameras", post(cameras::enrol))
        .route("/api/recordings/{recording}", get(recording::state))
        .route(
            "/api/recordings/{recording}/finish",
            post(recording::finish),
        )
        .route("/api/log/checkpoint", get(export::checkpoint))
        .route("/api/log/consistency", get(export::consistency))
        .route("/api/log/bundle", get(export::full_log))
        .route("/uploads", post(upload::create).options(upload::options))
        // Upload bodies are read piece by piece and bounded by the declared length.
        .route(
            "/uploads/{id}",
            axum::routing::patch(upload::patch)
                .head(upload::head)
                .layer(DefaultBodyLimit::disable()),
        )
        .with_state(app)
}
