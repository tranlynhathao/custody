//! Asks outside witnesses to cosign the checkpoints this service publishes. A witness that will
//! not sign, because the log it saw is not the log now offered, is the alarm; so the checkpoint
//! is still published, without that signature, and a reader who asks for it sees it missing.

use crate::ledger::Writer;
use anyhow::{bail, Context};
use custody_core::bundle::encode_proof;
use custody_core::note::WitnessKey;
use reqwest::StatusCode;
use std::time::Duration;
use tokio::sync::Mutex;

struct Remote {
    url: String,
    key: WitnessKey,
    /// The size this witness cosigned last, as far as we know.
    seen: u64,
}

#[derive(Default)]
struct State {
    remotes: Vec<Remote>,
    /// The last checkpoint every witness signed, by its size.
    complete: Option<(u64, String)>,
}

#[derive(Default)]
pub struct Witnesses {
    state: Mutex<State>,
    http: reqwest::Client,
}

impl Witnesses {
    /// Each entry is the witness's address and its verifier key.
    pub fn new(list: &[(String, String)]) -> anyhow::Result<Self> {
        let remotes = list
            .iter()
            .map(|(url, key)| {
                Ok(Remote {
                    url: format!("{}/add-checkpoint", url.trim_end_matches('/')),
                    key: WitnessKey::parse(key).context("a witness's verifier key")?,
                    seen: 0,
                })
            })
            .collect::<anyhow::Result<_>>()?;
        Ok(Self {
            state: Mutex::new(State {
                remotes,
                complete: None,
            }),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(3))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
        })
    }

    /// The checkpoint of the log as it now is, with every cosignature that can be had.
    pub async fn checkpoint(&self, log: &Writer<'_>) -> String {
        let note = log.checkpoint();
        let size = log.tree().len();
        let mut state = self.state.lock().await;
        if let Some((done, cosigned)) = &state.complete {
            if *done == size {
                return cosigned.clone();
            }
        }
        let mut cosigned = note.clone();
        let mut all = true;
        for remote in &mut state.remotes {
            match self.ask(remote, log, &note).await {
                Ok(line) => cosigned.push_str(&line),
                Err(e) => {
                    all = false;
                    tracing::error!("witness {}: {e:#}", remote.key.name());
                }
            }
        }
        if all {
            state.complete = Some((size, cosigned.clone()));
        }
        cosigned
    }

    async fn ask(
        &self,
        remote: &mut Remote,
        log: &Writer<'_>,
        note: &str,
    ) -> anyhow::Result<String> {
        let size = log.tree().len();
        // The second try starts from the size the witness answers with.
        for _ in 0..2 {
            let old = remote.seen.min(size);
            let proof = log.tree().consistency_proof(old, size).unwrap_or_default();
            let mut body = format!("old {old}\n");
            for hash in encode_proof(&proof) {
                body.push_str(&hash);
                body.push('\n');
            }
            body.push('\n');
            body.push_str(note);
            let response = self.http.post(&remote.url).body(body).send().await?;
            let status = response.status();
            let text = response.text().await?;
            match status {
                StatusCode::OK => {
                    remote
                        .key
                        .verify(&format!("{note}{text}"))
                        .context("its signature does not verify")?;
                    remote.seen = size;
                    return Ok(text);
                }
                StatusCode::CONFLICT => {
                    let theirs: u64 = text.trim().parse().context("its tree size")?;
                    if theirs > size {
                        bail!("it has cosigned {theirs} entries and this log has {size}: the log was cut or rebuilt");
                    }
                    remote.seen = theirs;
                }
                StatusCode::UNPROCESSABLE_ENTITY => bail!(
                    "this log does not extend the {old} entries it cosigned: the past was rewritten"
                ),
                other => bail!("answered {other}: {}", text.trim()),
            }
        }
        bail!("its tree size keeps changing")
    }

    pub async fn is_empty(&self) -> bool {
        self.state.lock().await.remotes.is_empty()
    }
}
