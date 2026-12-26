//! A witness, as in C2SP `tlog-witness`: it keeps the last tree it cosigned for each log, and
//! cosigns a new checkpoint only when a proof shows that the new tree contains that one. Whoever
//! holds a log's key can sign any history, but cannot get this signature for a rewritten one.

mod cameras;

use axum::extract::{DefaultBodyLimit, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use custody_core::camera::CameraKey;
use custody_core::merkle::{empty_root, verify_consistency, Hash};
use custody_core::note::{Checkpoint, Cosigner, VerifierKey, WitnessKey};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// The longest proof the protocol allows.
const MAX_PROOF: usize = 63;

/// Why a checkpoint was not cosigned, with the status the protocol gives each reason.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    Malformed,
    UnknownLog,
    NotSigned,
    /// The request starts from another size than the last one cosigned, which is this one.
    Conflict(u64),
    /// The new tree does not contain the last one cosigned.
    Inconsistent,
    Storage(String),
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        match self {
            Refusal::Malformed => (StatusCode::BAD_REQUEST, "malformed request").into_response(),
            Refusal::UnknownLog => (StatusCode::NOT_FOUND, "unknown log").into_response(),
            Refusal::NotSigned => (StatusCode::FORBIDDEN, "not signed by the log").into_response(),
            Refusal::Conflict(size) => (
                StatusCode::CONFLICT,
                [(header::CONTENT_TYPE, "text/x.tlog.size")],
                format!("{size}\n"),
            )
                .into_response(),
            Refusal::Inconsistent => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "the tree does not extend the last cosigned one",
            )
                .into_response(),
            Refusal::Storage(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
        }
    }
}

pub struct Witness {
    signer: Cosigner,
    logs: Vec<VerifierKey>,
    /// One file per log: the size and root last cosigned. Losing it lets a log start over.
    state: Mutex<PathBuf>,
    /// The TPM makers whose cameras it will try.
    tpm_makers: Vec<Vec<u8>>,
    pending: Mutex<cameras::Pending>,
    /// Cameras named to it, beside those it admitted.
    cameras: Vec<CameraKey>,
}

struct Request {
    old: u64,
    proof: Vec<Hash>,
    note: String,
}

fn parse(body: &str) -> Option<Request> {
    let (head, note) = body.split_once("\n\n")?;
    let mut lines = head.split('\n');
    let old = lines.next()?.strip_prefix("old ")?;
    if old != "0" && (old.starts_with('0') || !old.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let proof = lines
        .map(|l| B64.decode(l).ok()?.try_into().ok())
        .collect::<Option<Vec<Hash>>>()?;
    (proof.len() <= MAX_PROOF).then_some(Request {
        old: old.parse().ok()?,
        proof,
        note: note.to_string(),
    })
}

impl Witness {
    pub fn new(signer: Cosigner, logs: Vec<VerifierKey>, state: PathBuf) -> anyhow::Result<Self> {
        std::fs::create_dir_all(&state)?;
        Ok(Self {
            signer,
            logs,
            state: Mutex::new(state),
            tpm_makers: Vec::new(),
            pending: Mutex::default(),
            cameras: Vec::new(),
        })
    }

    /// Keep the newest link of these cameras, whose keys are files.
    pub fn with_cameras(mut self, cameras: Vec<CameraKey>) -> Self {
        self.cameras = cameras;
        self
    }

    /// Also try the chips of cameras whose TPM one of these makers certified (DER).
    pub fn with_tpm_makers(mut self, makers: Vec<Vec<u8>>) -> Self {
        self.tpm_makers = makers;
        self
    }

    pub fn verifier(&self) -> WitnessKey {
        self.signer.verifier()
    }

    /// The signature line for the checkpoint in `body`, after recording its tree.
    pub fn add_checkpoint(&self, body: &str) -> Result<String, Refusal> {
        let request = parse(body).ok_or(Refusal::Malformed)?;
        let origin = request.note.split('\n').next().unwrap_or_default();
        let log = self
            .logs
            .iter()
            .find(|k| k.name() == origin)
            .ok_or(Refusal::UnknownLog)?;
        let new = Checkpoint::open(&request.note, log).map_err(|_| Refusal::NotSigned)?;
        if request.old > new.size {
            return Err(Refusal::Malformed);
        }

        // Held until the new tree is on disk, so that two requests cannot both start from the
        // same old one.
        let folder = self.state.lock().expect("no panic while held");
        let path = folder.join(hex::encode(Sha256::digest(origin.as_bytes())));
        let (size, root) = read(&path).map_err(Refusal::Storage)?;
        if request.old != size {
            return Err(Refusal::Conflict(size));
        }
        if new.size == 0 && new.root != empty_root()
            || !verify_consistency(size, new.size, &request.proof, &root, &new.root)
        {
            return Err(Refusal::Inconsistent);
        }
        write(&path, new.size, &new.root).map_err(|e| Refusal::Storage(e.to_string()))?;
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        self.signer
            .cosign(&request.note, time)
            .map_err(|_| Refusal::Malformed)
    }
}

fn read(path: &std::path::Path) -> Result<(u64, Hash), String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((0, empty_root())),
        Err(e) => return Err(e.to_string()),
    };
    let damaged = || format!("{} is damaged", path.display());
    let (size, root) = text.trim_end().split_once('\n').ok_or_else(damaged)?;
    Ok((
        size.parse().map_err(|_| damaged())?,
        B64.decode(root)
            .ok()
            .and_then(|r| r.try_into().ok())
            .ok_or_else(damaged)?,
    ))
}

/// Replaces the file in one step and waits for the disk: a signature must never outlive the
/// memory of what was signed.
fn write(path: &std::path::Path, size: u64, root: &Hash) -> std::io::Result<()> {
    let temporary = path.with_extension("new");
    let mut file = std::fs::File::create(&temporary)?;
    writeln!(file, "{size}\n{}", B64.encode(root))?;
    file.sync_all()?;
    std::fs::rename(&temporary, path)?;
    std::fs::File::open(path.parent().unwrap_or(path))?.sync_all()
}

pub fn router(witness: Arc<Witness>) -> Router {
    Router::new()
        .route("/add-checkpoint", post(add))
        .route("/cameras/challenge", post(cameras::challenge))
        .route("/cameras", post(cameras::admit))
        .route("/recordings", post(cameras::hear))
        .route("/recordings/{recording}", get(cameras::heard))
        .route("/health", get(|| async { "ok" }))
        .layer(DefaultBodyLimit::max(16 << 10))
        .with_state(witness)
}

async fn add(State(witness): State<Arc<Witness>>, body: String) -> Result<String, Refusal> {
    witness.add_checkpoint(&body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use custody_core::merkle::{leaf_hash, Tree};
    use custody_core::note::NoteSigner;

    const LOG: &str = "custody.example/log/test";

    fn tree(entries: &[&str]) -> Tree {
        Tree::from_leaf_hashes(entries.iter().map(|e| leaf_hash(e.as_bytes())))
    }

    fn request(log: &NoteSigner, old: u64, new: &Tree) -> String {
        let mut body = format!("old {old}\n");
        for hash in new.consistency_proof(old, new.len()).unwrap_or_default() {
            body.push_str(&format!("{}\n", B64.encode(hash)));
        }
        body.push('\n');
        body.push_str(&log.checkpoint(new.len(), &new.root()));
        body
    }

    fn witness(name: &str) -> (Witness, NoteSigner) {
        let log = NoteSigner::new(LOG, [9; 32]).unwrap();
        let folder = std::env::temp_dir().join(format!("witness-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let signer = Cosigner::new("witness.example/w1", [5; 32]).unwrap();
        (
            Witness::new(signer, vec![log.verifier()], folder).unwrap(),
            log,
        )
    }

    #[test]
    fn cosigns_a_growing_log_and_nothing_else() {
        let (witness, log) = witness("grow");
        let first = tree(&["a", "b", "c"]);
        let body = request(&log, 0, &first);
        let line = witness.add_checkpoint(&body).unwrap();
        let note = format!("{}{line}", log.checkpoint(3, &first.root()));
        assert!(witness.verifier().verify(&note).is_ok());
        assert_eq!(Checkpoint::open(&note, &log.verifier()).unwrap().size, 3);

        // The same request again starts from a size that is no longer the last one.
        assert_eq!(witness.add_checkpoint(&body), Err(Refusal::Conflict(3)));
        let longer = tree(&["a", "b", "c", "d", "e"]);
        witness.add_checkpoint(&request(&log, 3, &longer)).unwrap();

        // Signed by the log's own key, but the second entry is another one.
        let rebuilt = tree(&["a", "x", "c", "d", "e", "f"]);
        assert_eq!(
            witness.add_checkpoint(&request(&log, 5, &rebuilt)),
            Err(Refusal::Inconsistent)
        );
        // The same length with another content, and a shorter history.
        let forked = tree(&["a", "b", "c", "d", "x"]);
        assert_eq!(
            witness.add_checkpoint(&request(&log, 5, &forked)),
            Err(Refusal::Inconsistent)
        );
        assert_eq!(
            witness.add_checkpoint(&request(&log, 3, &tree(&["a", "b", "c", "d"]))),
            Err(Refusal::Conflict(5))
        );
    }

    #[test]
    fn answers_only_for_logs_it_was_told_about() {
        let (witness, log) = witness("logs");
        let entries = tree(&["a"]);
        let other = NoteSigner::new("other.example/log", [9; 32]).unwrap();
        assert_eq!(
            witness.add_checkpoint(&request(&other, 0, &entries)),
            Err(Refusal::UnknownLog)
        );
        let impostor = NoteSigner::new(LOG, [8; 32]).unwrap();
        assert_eq!(
            witness.add_checkpoint(&request(&impostor, 0, &entries)),
            Err(Refusal::NotSigned)
        );
        assert_eq!(witness.add_checkpoint("nonsense"), Err(Refusal::Malformed));
        let mut past = request(&log, 0, &entries);
        past.replace_range(.."old 0".len(), "old 7");
        assert_eq!(witness.add_checkpoint(&past), Err(Refusal::Malformed));
    }
}
