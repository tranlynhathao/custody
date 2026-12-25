//! Asks outside witnesses to cosign the checkpoints this service publishes. A witness that will
//! not sign, because the log it saw is not the log now offered, is the alarm: the checkpoint is
//! then published without that signature, and an export, which needs a quorum of them, fails.

use crate::ledger::Ledger;
use anyhow::{bail, ensure, Context};
use custody_core::bundle::encode_proof;
use custody_core::note::WitnessKey;
use reqwest::StatusCode;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, MutexGuard};

struct Remote {
    url: String,
    key: WitnessKey,
    /// The size this witness cosigned last, as far as we know.
    seen: u64,
    /// Its signature of the checkpoint of that many entries, once we have one.
    signed: Option<(u64, String)>,
}

pub struct Witnesses {
    remotes: Mutex<Vec<Remote>>,
    count: usize,
    quorum: usize,
    http: reqwest::Client,
}

/// How long an export waits for enough witnesses.
const WAIT: Duration = Duration::from_secs(10);

impl Witnesses {
    /// Each entry is the witness's address and its verifier key. An export needs `quorum` of
    /// them to have signed; all of them unless said otherwise.
    pub fn new(list: &[(String, String)], quorum: Option<usize>) -> anyhow::Result<Self> {
        let remotes = list
            .iter()
            .map(|(url, key)| {
                Ok(Remote {
                    url: format!("{}/add-checkpoint", url.trim_end_matches('/')),
                    key: WitnessKey::parse(key).context("a witness's verifier key")?,
                    seen: 0,
                    signed: None,
                })
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        let count = remotes.len();
        let quorum = quorum.unwrap_or(count);
        ensure!(
            quorum <= count && (quorum > 0 || count == 0),
            "a quorum of {quorum} witnesses out of {count}"
        );
        Ok(Self {
            remotes: Mutex::new(remotes),
            count,
            quorum,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(3))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn quorum(&self) -> usize {
        self.quorum
    }

    /// Waits for the witnesses to be free. Take this before the writer of the log, read the
    /// checkpoint, drop the writer, then sign: no one can show the witnesses a newer tree in
    /// between, and the log is not held up while they answer.
    pub async fn turn(&self) -> Turn<'_> {
        Turn {
            remotes: self.remotes.lock().await,
            of: self,
        }
    }
}

pub struct Turn<'a> {
    remotes: MutexGuard<'a, Vec<Remote>>,
    of: &'a Witnesses,
}

impl Turn<'_> {
    /// `note`, the checkpoint of `size` entries, with every cosignature that can be had now, and
    /// how many there are.
    pub async fn sign(&mut self, ledger: &Ledger, note: &str, size: u64) -> (String, usize) {
        let http = &self.of.http;
        let asked = self
            .remotes
            .iter_mut()
            .filter(|r| r.signed.as_ref().is_none_or(|(n, _)| *n != size))
            .map(|remote| async move {
                match ask(http, remote, ledger, note, size).await {
                    Ok(line) => remote.signed = Some((size, line)),
                    Err(e) => tracing::error!("witness {}: {e:#}", remote.key.name()),
                }
            });
        futures::future::join_all(asked).await;
        let mut cosigned = note.to_string();
        let mut signatures = 0;
        for (n, line) in self.remotes.iter().filter_map(|r| r.signed.as_ref()) {
            if *n == size {
                cosigned.push_str(line);
                signatures += 1;
            }
        }
        (cosigned, signatures)
    }

    /// As [`Turn::sign`], asking again for a while until a quorum has signed.
    pub async fn sign_by_quorum(
        &mut self,
        ledger: &Ledger,
        note: &str,
        size: u64,
    ) -> Option<String> {
        let started = Instant::now();
        loop {
            let (cosigned, signatures) = self.sign(ledger, note, size).await;
            if signatures >= self.of.quorum {
                return Some(cosigned);
            }
            if started.elapsed() >= WAIT {
                return None;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}

async fn ask(
    http: &reqwest::Client,
    remote: &mut Remote,
    ledger: &Ledger,
    note: &str,
    size: u64,
) -> anyhow::Result<String> {
    // The second try starts from the size the witness answers with.
    for _ in 0..2 {
        let old = remote.seen.min(size);
        let proof = ledger.consistency_proof(old, size).await;
        let mut body = format!("old {old}\n");
        for hash in encode_proof(&proof) {
            body.push_str(&hash);
            body.push('\n');
        }
        body.push('\n');
        body.push_str(note);
        let response = http.post(&remote.url).body(body).send().await?;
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
