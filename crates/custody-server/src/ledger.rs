//! The single writer of the log. The database holds the lines; the tree lives in memory
//! and is compared with the last signed checkpoint before the service accepts anything.

use crate::error::{Error, Result};
use crate::shared;
use anyhow::{bail, Context};
use custody_core::entry::{Entry, Event};
use custody_core::merkle::{leaf_hash, Hash, Tree};
use custody_core::note::{Checkpoint, NoteSigner, VerifierKey};
use deadpool_postgres::{Object, Transaction};
use std::collections::HashMap;
use std::path::PathBuf;
use time::format_description::well_known::Rfc3339;
use tokio::sync::{Mutex, MutexGuard};
use tokio_postgres::{Client, GenericClient};

pub fn now() -> String {
    let t = time::OffsetDateTime::now_utc();
    t.replace_nanosecond(0)
        .unwrap_or(t)
        .format(&Rfc3339)
        .expect("a date in this era")
}

/// What a handler wants recorded; the ledger gives it a number, a time and a link to its history.
pub struct Draft {
    pub actor: String,
    pub case: String,
    pub item: Option<String>,
    pub event: Event,
}

#[derive(Default)]
struct State {
    tree: Tree,
    /// Next position and last leaf of every history.
    heads: HashMap<String, (u64, String)>,
    stale: bool,
}

pub struct Ledger {
    signer: NoteSigner,
    /// The last checkpoint, kept outside the database so that cutting rows off is noticed.
    anchor: Option<PathBuf>,
    state: Mutex<State>,
}

impl State {
    /// Takes the next row of the log, after checking that it follows the rows before it.
    fn push(&mut self, seq: i64, subject: String, data: &str) -> anyhow::Result<()> {
        let entry =
            Entry::decode(data).with_context(|| format!("log row {seq} is not an entry"))?;
        if seq as u64 != self.tree.len() || entry.seq != seq as u64 || entry.subject() != subject {
            bail!("log row {seq} is out of place: rows are missing or were edited");
        }
        let (n, prev) = self
            .heads
            .get(&subject)
            .map_or((0, None), |(n, h)| (*n, Some(h.clone())));
        if entry.n != n || entry.prev != prev {
            bail!("log row {seq} does not continue the history of {subject}");
        }
        let leaf = leaf_hash(data.as_bytes());
        self.tree.push(leaf);
        self.heads.insert(subject, (n + 1, hex::encode(leaf)));
        Ok(())
    }

    /// Takes in the rows written since it last looked, by this instance or by another. Rows
    /// become visible in order, as only one writer commits at a time.
    async fn catch_up<C: GenericClient>(&mut self, db: &C) -> anyhow::Result<()> {
        let from = self.tree.len() as i64;
        for row in db
            .query(
                "SELECT seq, subject, data FROM log WHERE seq >= $1 ORDER BY seq",
                &[&from],
            )
            .await?
        {
            self.push(row.get(0), row.get(1), row.get(2))?;
        }
        Ok(())
    }
}

async fn load(db: &Client) -> anyhow::Result<State> {
    let mut state = State::default();
    state.catch_up(db).await?;
    Ok(state)
}

impl Ledger {
    /// Refuses a log that does not extend the saved checkpoint, and a log with entries whose
    /// saved checkpoint is gone, unless the operator accepts that with `accept_missing`.
    pub async fn open(
        db: &Client,
        signer: NoteSigner,
        anchor: Option<PathBuf>,
        accept_missing: bool,
    ) -> anyhow::Result<Self> {
        let state = load(db).await?;
        if let Some(path) = &anchor {
            match std::fs::read_to_string(path) {
                Ok(note) => {
                    let seen = Checkpoint::open(&note, &signer.verifier())
                        .context("the saved checkpoint")?;
                    if state.tree.root_at(seen.size) != Some(seen.root) {
                        bail!(
                            "the database holds {} entries that do not extend the signed checkpoint of {}: the log was cut or rewritten",
                            state.tree.len(),
                            seen.size
                        );
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if !state.tree.is_empty() && !accept_missing {
                        bail!(
                            "the log has {} entries but {} is gone, so a cut log would pass unnoticed; restore it or start once with --accept-missing-checkpoint",
                            state.tree.len(),
                            path.display()
                        );
                    }
                    std::fs::write(
                        path,
                        signer.checkpoint(state.tree.len(), &state.tree.root()),
                    )?;
                }
                Err(e) => return Err(e).context("read the saved checkpoint"),
            }
        }
        Ok(Self {
            signer,
            anchor,
            state: Mutex::new(state),
        })
    }

    pub fn verifier(&self) -> VerifierKey {
        self.signer.verifier()
    }

    /// The proof that the first `size` entries extend the first `old`. Do not call this while
    /// holding the [`Writer`].
    pub async fn consistency_proof(&self, old: u64, size: u64) -> Vec<Hash> {
        let state = self.state.lock().await;
        state.tree.consistency_proof(old, size).unwrap_or_default()
    }

    /// The log as it now stands, held against other requests of this instance. To write, open
    /// the transaction with [`Writer::transaction`]; entries count only after [`Writer::commit`].
    pub async fn writer(&self, db: &Client) -> Result<Writer<'_>> {
        let mut state = self.state.lock().await;
        if state.stale {
            *state = load(db).await?;
        } else {
            state.catch_up(db).await?;
        }
        Ok(Writer {
            ledger: self,
            state,
            staged: Vec::new(),
        })
    }
}

pub struct Writer<'a> {
    ledger: &'a Ledger,
    state: MutexGuard<'a, State>,
    staged: Vec<(String, u64, Hash)>,
}

impl Writer<'_> {
    /// A transaction in which nobody else, in this instance or another, can write to the log or
    /// run a step that writes to it. Checks made inside it still hold when it commits.
    pub async fn transaction<'c>(&mut self, db: &'c mut Object) -> Result<Transaction<'c>> {
        self.staged.clear();
        let tx = shared::hold(db, shared::LOG).await?;
        self.state.catch_up(&*tx).await?;
        Ok(tx)
    }

    /// Call [`Writer::transaction`] for `tx`: without its lock two instances could write the
    /// same line number, which the database refuses.
    pub async fn record(&mut self, tx: &Transaction<'_>, draft: Draft) -> Result<Entry> {
        let seq = self.state.tree.len() + self.staged.len() as u64;
        let mut entry = Entry {
            v: 1,
            seq,
            time: now(),
            actor: draft.actor,
            case: draft.case,
            item: draft.item,
            n: 0,
            prev: None,
            event: draft.event,
        };
        let subject = entry.subject();
        if let Some((_, n, leaf)) = self.staged.iter().rev().find(|(s, ..)| *s == subject) {
            (entry.n, entry.prev) = (n + 1, Some(hex::encode(leaf)));
        } else if let Some((n, leaf)) = self.state.heads.get(&subject) {
            (entry.n, entry.prev) = (*n, Some(leaf.clone()));
        }
        let data = entry.encode();
        tx.execute(
            "INSERT INTO log (seq, subject, data) VALUES ($1, $2, $3)",
            &[&(seq as i64), &subject, &data],
        )
        .await?;
        self.staged
            .push((subject, entry.n, leaf_hash(data.as_bytes())));
        Ok(entry)
    }

    /// Commits the transaction, then adds its entries to the tree and saves the new checkpoint.
    pub async fn commit(&mut self, tx: Transaction<'_>) -> Result<()> {
        // If the outcome of the commit is unknown, the next writer reads the log again.
        self.state.stale = true;
        tx.commit().await?;
        for (subject, n, leaf) in self.staged.drain(..) {
            self.state.tree.push(leaf);
            self.state.heads.insert(subject, (n + 1, hex::encode(leaf)));
        }
        self.state.stale = false;
        if let Some(path) = &self.ledger.anchor {
            let newer = std::fs::read_to_string(path)
                .ok()
                .and_then(|note| Checkpoint::open(&note, &self.ledger.signer.verifier()).ok());
            if newer.is_some_and(|c| c.size > self.state.tree.len()) {
                return Ok(());
            }
            let temporary = path.with_extension(format!("new.{}", std::process::id()));
            std::fs::write(&temporary, self.checkpoint())
                .and_then(|()| std::fs::rename(&temporary, path))
                .map_err(|e| Error::Internal(anyhow::anyhow!("save the checkpoint: {e}")))?;
        }
        Ok(())
    }

    pub fn tree(&self) -> &Tree {
        &self.state.tree
    }

    pub fn checkpoint(&self) -> String {
        self.ledger
            .signer
            .checkpoint(self.state.tree.len(), &self.state.tree.root())
    }
}
