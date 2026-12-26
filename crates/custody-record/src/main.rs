//! A stand-in for a body camera. ffmpeg cuts what it records into pieces of one second; each
//! piece is signed as it appears, chained to the one before, kept on disk and sent on. Pull the
//! plug or the network at any moment: what was signed stays provable and can be sent later.
//!
//! The key is in a TPM (`enrol`), where it signs and cannot be read out, or a file (`keygen`),
//! which anyone who takes the camera can copy.

use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use clap::{Parser, Subcommand};
use custody_core::camera::{sha256_hex, CameraKey, Chain, Link};
use custody_core::enrol::{Answer, Ask, Challenge};
use custody_core::note::NoteSigner;
use reqwest::blocking::Client;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod tpm;

enum Signer {
    File(NoteSigner),
    Tpm(tpm::Tpm, CameraKey),
}

impl Signer {
    fn key(&self) -> CameraKey {
        match self {
            Signer::File(signer) => CameraKey::File(signer.verifier()),
            Signer::Tpm(_, key) => key.clone(),
        }
    }

    fn sign(&self, link: &Link) -> Result<String> {
        match self {
            Signer::File(signer) => Ok(link.sign(signer)),
            Signer::Tpm(tpm, key) => tpm.sign(key, link),
        }
    }
}

#[derive(Parser)]
#[command(version, about = "Record footage that is signed second by second")]
struct Cli {
    #[command(subcommand)]
    command: Do,
}

#[derive(clap::Args)]
struct Service {
    /// Address of the service.
    #[arg(long, env = "CUSTODY_SERVER")]
    server: String,
    /// Sign-in token of the officer who wears the camera.
    #[arg(long, env = "CUSTODY_TOKEN", hide_env_values = true)]
    token: String,
    /// Stop trying after this many seconds without an answer; `send` carries on later.
    #[arg(long, default_value_t = 60)]
    give_up: u64,
}

#[derive(Subcommand)]
enum Do {
    /// Have the service let in a camera whose key is in its TPM. The token must be a
    /// supervisor's.
    Enrol {
        #[command(flatten)]
        service: Service,
        /// A witness that should try the chip too, so that nobody need take the service's word
        /// for it.
        #[arg(long)]
        witness: Option<String>,
        /// How tpm2-tools reaches the TPM.
        #[arg(long, default_value = "device:/dev/tpmrm0")]
        tpm: String,
        #[arg(long)]
        name: String,
        /// Where to note which TPM and key this camera signs with. Holds no secret.
        #[arg(long)]
        key: PathBuf,
    },
    /// Make a key kept as a file and print the public half, which the service is given.
    Keygen {
        #[arg(long)]
        name: String,
        #[arg(long)]
        key: PathBuf,
    },
    /// Record into the spool and send as it goes.
    Record {
        #[command(flatten)]
        service: Service,
        #[arg(long)]
        key: PathBuf,
        #[arg(long)]
        case: String,
        #[arg(long, default_value = "camera.ts")]
        name: String,
        /// Where signed seconds wait until they are sent.
        #[arg(long)]
        spool: PathBuf,
        /// A video to play as the camera's picture; a test pattern and a tone without it.
        #[arg(long)]
        source: Option<PathBuf>,
        /// A witness to tell the newest link as each second is signed: the service then cannot
        /// drop the end of the recording unseen.
        #[arg(long)]
        witness: Option<String>,
        /// Stop after this many seconds.
        #[arg(long)]
        seconds: Option<u32>,
    },
    /// Send what a stopped camera left in the spool.
    Send {
        #[command(flatten)]
        service: Service,
        #[arg(long)]
        spool: PathBuf,
        /// A witness to tell the newest link of each recording.
        #[arg(long)]
        witness: Option<String>,
        /// Also tell the service that no more will come, so that it makes an item of it.
        #[arg(long)]
        finish: bool,
    },
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Do::Keygen { name, key } => keygen(&name, &key),
        Do::Enrol {
            service,
            witness,
            tpm,
            name,
            key,
        } => enrol(&service, witness.as_deref(), &tpm, &name, &key),
        Do::Record {
            service,
            key,
            case,
            name,
            spool,
            source,
            witness,
            seconds,
        } => record(
            &service,
            witness.as_deref(),
            &key,
            &case,
            &name,
            &spool,
            source,
            seconds,
        ),
        Do::Send {
            service,
            spool,
            witness,
            finish,
        } => {
            let mut left = 0;
            for entry in
                fs::read_dir(&spool).with_context(|| format!("no spool at {}", spool.display()))?
            {
                let dir = entry?.path();
                if dir.join("case").exists() {
                    if let Some(witness) = &witness {
                        if !tell(witness, &dir, service.give_up, &AtomicBool::new(true))? {
                            eprintln!("the witness was not told of {}", dir.display());
                        }
                    }
                    left += usize::from(!send(&service, &dir, finish, &AtomicBool::new(true))?);
                }
            }
            ensure!(
                left == 0,
                "{left} recordings could not be sent; they stay in the spool"
            );
            Ok(())
        }
    }
}

fn keygen(name: &str, path: &Path) -> Result<()> {
    let seed: [u8; 32] = rand::random();
    let signer = NoteSigner::new(name, seed).context("the name has no spaces or plus signs")?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("create {}", path.display()))?;
    writeln!(file, "{name}\n{}", hex::encode(seed))?;
    println!("{}", signer.verifier().encode());
    Ok(())
}

#[derive(serde::Deserialize)]
struct Enrolled {
    camera: String,
}

#[derive(serde::Deserialize)]
struct Vouched {
    statement: String,
}

fn answered<T: serde::de::DeserializeOwned>(response: reqwest::blocking::Response) -> Result<T> {
    let status = response.status();
    if !status.is_success() {
        bail!("refused: {status} {}", response.text()?);
    }
    Ok(response.json()?)
}

/// The conversation that shows a chip, held with whoever `post` reaches.
fn convince<T: serde::de::DeserializeOwned>(
    tpm: &tpm::Tpm,
    ask: &Ask,
    witnessed: Vec<String>,
    post: impl Fn(&str, &serde_json::Value) -> Result<reqwest::blocking::Response>,
) -> Result<T> {
    let challenge: Challenge = answered(post("/challenge", &serde_json::to_value(ask)?)?)?;
    let secret = tpm.activate(&B64.decode(&challenge.credential)?)?;
    let (certify, signature) = tpm.certify()?;
    let (time, time_signature) = tpm.time(challenge.id.as_bytes())?;
    let answer = Answer {
        id: challenge.id,
        secret: B64.encode(secret),
        camera_key: B64.encode(tpm.camera()?),
        certify: B64.encode(certify),
        signature: B64.encode(signature),
        time: B64.encode(time),
        time_signature: B64.encode(time_signature),
        witnessed,
    };
    answered(post("", &serde_json::to_value(answer)?)?)
}

fn enrol(
    service: &Service,
    witness: Option<&str>,
    tcti: &str,
    name: &str,
    key: &Path,
) -> Result<()> {
    let tpm = tpm::Tpm::open(tcti)?;
    let ask = Ask {
        name: name.to_string(),
        ek_certificate: B64.encode(tpm.endorsement()?),
        attestation_key: B64.encode(tpm.attestation()?),
    };
    tpm.camera()?;
    let client = Client::builder().timeout(Duration::from_secs(30)).build()?;
    let mut witnessed = Vec::new();
    if let Some(witness) = witness {
        let at = format!("{}/cameras", witness.trim_end_matches('/'));
        let vouched: Vouched = convince(&tpm, &ask, Vec::new(), |path, body| {
            Ok(client.post(format!("{at}{path}")).json(body).send()?)
        })
        .context("the witness")?;
        witnessed.push(vouched.statement);
    }
    let at = format!("{}/api/cameras", service.server.trim_end_matches('/'));
    let enrolled: Enrolled = convince(&tpm, &ask, witnessed, |path, body| {
        let request = client
            .post(format!("{at}{path}"))
            .bearer_auth(&service.token);
        Ok(request.json(body).send()?)
    })
    .context("the service")?;
    tpm::write_key_file(key, tcti, &enrolled.camera)?;
    println!("{}", enrolled.camera);
    Ok(())
}

fn signer(path: &Path) -> Result<Signer> {
    let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    if text.starts_with("tpm2\n") {
        let (tpm, key) = tpm::from_key_file(&text)?;
        return Ok(Signer::Tpm(tpm, key));
    }
    let (name, seed) = text.trim().split_once('\n').context("not a camera key")?;
    let seed = hex::decode(seed)?
        .try_into()
        .ok()
        .context("not a camera key")?;
    Ok(Signer::File(NoteSigner::new(name, seed)?))
}

/// Written whole or not at all, and on the disk before anything else happens.
fn keep(path: &Path, data: &[u8]) -> Result<()> {
    let part = path.with_extension("part");
    let mut file = fs::File::create(&part)?;
    file.write_all(data)?;
    file.sync_all()?;
    fs::rename(part, path)?;
    fs::File::open(path.parent().context("in a folder")?)?.sync_all()?;
    Ok(())
}

fn piece(dir: &Path, seq: u32, kind: &str) -> PathBuf {
    dir.join(format!("{seq:06}.{kind}"))
}

/// Signs the next second and puts its footage and link in the spool.
fn sign(dir: &Path, camera: &Signer, chain: &mut Chain, id: &str, footage: &[u8]) -> Result<()> {
    let seq = chain.links;
    let link = Link {
        recording: id.to_string(),
        seq,
        time_ms: SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64,
        size: footage.len() as u64,
        sha256: sha256_hex(footage),
        prev: (seq > 0).then(|| chain.head.clone()),
        last: footage.is_empty(),
    };
    let note = camera.sign(&link)?;
    chain
        .push(&note, &camera.key())
        .map_err(|why| anyhow::anyhow!("link {seq} {why}"))?;
    // The footage first: a link must never be on disk without what it signed.
    keep(&piece(dir, seq, "ts"), footage)?;
    keep(&piece(dir, seq, "link"), note.as_bytes())
}

fn ffmpeg(source: Option<PathBuf>, seconds: Option<u32>, dir: &Path) -> Command {
    let mut command = Command::new("ffmpeg");
    command.args(["-nostdin", "-loglevel", "error", "-re"]);
    match source {
        Some(file) => command.arg("-i").arg(file),
        None => command.args([
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=15",
            "-re",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100",
        ]),
    };
    if let Some(seconds) = seconds {
        command.args(["-t", &seconds.to_string()]);
    }
    command
        .args([
            "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p",
        ])
        // A frame that stands alone at each whole second, so that the cut falls there.
        .args([
            "-force_key_frames",
            "expr:gte(t,n_forced)",
            "-sc_threshold",
            "0",
        ])
        .args(["-c:a", "aac", "-f", "segment", "-segment_time", "1"])
        .args(["-segment_time_delta", "0.05", "-segment_format", "mpegts"])
        // The name of each piece is printed once the piece is complete.
        .args(["-segment_list", "pipe:1", "-segment_list_type", "flat"])
        .arg(dir.join("cut%06d.ts"))
        .stdout(Stdio::piped());
    command
}

#[allow(clippy::too_many_arguments)]
fn record(
    service: &Service,
    witness: Option<&str>,
    key: &Path,
    case: &str,
    name: &str,
    spool: &Path,
    source: Option<PathBuf>,
    seconds: Option<u32>,
) -> Result<()> {
    let camera = signer(key)?;
    let id = hex::encode(rand::random::<[u8; 16]>());
    let dir = spool.join(&id);
    fs::create_dir_all(&dir)?;
    keep(&dir.join("camera"), camera.key().encode().as_bytes())?;
    keep(&dir.join("name"), name.as_bytes())?;
    keep(&dir.join("case"), case.as_bytes())?;
    println!("recording {id}");

    let stopped = AtomicBool::new(false);
    let sent = std::thread::scope(|threads| {
        // Sending goes on beside recording, and recording never waits for it.
        let sender = threads.spawn(|| send(service, &dir, false, &stopped));
        let teller =
            witness.map(|witness| threads.spawn(|| tell(witness, &dir, service.give_up, &stopped)));
        let recorded = (|| {
            let mut child = ffmpeg(source, seconds, &dir)
                .spawn()
                .context("run ffmpeg")?;
            let mut chain = Chain::default();
            let pieces = BufReader::new(child.stdout.take().context("piped")?);
            for line in pieces.lines() {
                let line = line?;
                let cut = dir.join(Path::new(&line).file_name().context("a file name")?);
                let footage = fs::read(&cut)?;
                if !footage.is_empty() {
                    sign(&dir, &camera, &mut chain, &id, &footage)?;
                }
                fs::remove_file(cut)?;
            }
            ensure!(child.wait()?.success(), "ffmpeg failed");
            ensure!(chain.links > 0, "nothing was recorded");
            sign(&dir, &camera, &mut chain, &id, &[])
        })();
        stopped.store(true, Ordering::Release);
        let sent = sender.join().expect("the sender does not panic");
        if let Some(teller) = teller {
            if !teller.join().expect("the teller does not panic")? {
                eprintln!("the witness did not hear the newest second; `send --witness` tells it");
            }
        }
        recorded.and(sent)
    })?;
    ensure!(
        sent,
        "recorded, but not all of it was sent: run `custody-record send` later"
    );
    Ok(())
}

/// Sends the newest signed link of one recording to a witness, as long as new ones appear.
/// Only the newest matters: each link names the one before it. Returns false when the witness
/// could not be reached for too long.
fn tell(witness: &str, dir: &Path, give_up: u64, stopped: &AtomicBool) -> Result<bool> {
    let camera = fs::read_to_string(dir.join("camera")).context("no camera in the spool")?;
    let client = Client::builder().timeout(Duration::from_secs(10)).build()?;
    let url = format!("{}/recordings", witness.trim_end_matches('/'));
    let mut answered = Instant::now();
    let (mut newest, mut told) = (0, None);
    loop {
        let no_more = stopped.load(Ordering::Acquire);
        while piece(dir, newest + 1, "link").exists() {
            newest += 1;
        }
        let link = fs::read_to_string(piece(dir, newest, "link"));
        match link {
            Ok(link) if told != Some(newest) => {
                let body = serde_json::json!({ "camera": camera, "link": link });
                match client.post(&url).json(&body).send() {
                    Ok(response) if response.status().is_success() => {
                        (told, answered) = (Some(newest), Instant::now());
                        continue;
                    }
                    Ok(response) if response.status().is_client_error() => {
                        bail!("the witness refused: {}", response.text()?)
                    }
                    _ => {}
                }
                if answered.elapsed() > Duration::from_secs(give_up) {
                    return Ok(false);
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            _ if no_more => return Ok(told == Some(newest)),
            _ => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

#[derive(serde::Deserialize)]
struct Progress {
    next: u32,
    item: Option<String>,
}

/// Sends the signed seconds of one recording that the service does not have. Returns false when
/// the service could not be reached for too long; once `stopped`, returns when all is sent.
fn send(service: &Service, dir: &Path, finish: bool, stopped: &AtomicBool) -> Result<bool> {
    let read = |name: &str| {
        fs::read_to_string(dir.join(name)).with_context(|| format!("no {name} in the spool"))
    };
    let (case, camera, name) = (read("case")?, read("camera")?, read("name")?);
    let id = dir
        .file_name()
        .and_then(|n| n.to_str())
        .context("a recording folder")?;
    let server = service.server.trim_end_matches('/');
    let client = Client::builder().timeout(Duration::from_secs(30)).build()?;
    let mut answered = Instant::now();
    let mut next = None;
    loop {
        // Looked at before the spool is read: what was signed before the stop is then seen.
        let no_more = stopped.load(Ordering::Acquire);
        let attempt = (|| -> Result<Option<Progress>, reqwest::Error> {
            let at = match next {
                Some(at) => at,
                None => {
                    let state = client
                        .get(format!("{server}/api/recordings/{id}"))
                        .bearer_auth(&service.token)
                        .send()?;
                    match state.status() {
                        reqwest::StatusCode::NOT_FOUND => 0,
                        _ => state.error_for_status()?.json::<Progress>()?.next,
                    }
                }
            };
            next = Some(at);
            let (Ok(note), Ok(footage)) = (
                fs::read(piece(dir, at, "link")),
                fs::read(piece(dir, at, "ts")),
            ) else {
                return Ok(None);
            };
            let progress: Progress = client
                .put(format!("{server}/api/cases/{case}/recordings/{id}/{at}"))
                .bearer_auth(&service.token)
                .header("custody-link", B64.encode(note))
                .header("custody-camera", B64.encode(&camera))
                .header("custody-name", B64.encode(&name))
                .body(footage)
                .send()?
                .error_for_status()?
                .json()?;
            next = Some(progress.next);
            Ok(Some(progress))
        })();
        match attempt {
            Ok(Some(progress)) => {
                answered = Instant::now();
                if let Some(item) = progress.item {
                    println!("received as item {item}");
                    return Ok(true);
                }
            }
            Ok(None) if no_more => {
                if finish && next.is_some_and(|n| n > 0) {
                    let done: Progress = client
                        .post(format!("{server}/api/recordings/{id}/finish"))
                        .bearer_auth(&service.token)
                        .send()?
                        .error_for_status()?
                        .json()?;
                    if let Some(item) = done.item {
                        println!("received as item {item}");
                    }
                }
                return Ok(true);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            // Refused is final; an answer that did not come is tried again.
            Err(e)
                if e.status()
                    .is_some_and(|s| s.is_client_error() && s.as_u16() != 409) =>
            {
                bail!("the service refused: {e}")
            }
            Err(e) => {
                if answered.elapsed() > Duration::from_secs(service.give_up) {
                    eprintln!("no answer from the service: {e}");
                    return Ok(false);
                }
                next = None;
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }
}
