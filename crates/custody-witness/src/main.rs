use anyhow::{Context, Result};
use clap::Parser;
use custody_core::camera::CameraKey;
use custody_core::note::{Cosigner, VerifierKey};
use custody_witness::{router, Witness};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Cosign the checkpoints of the logs named here, and only while they grow without rewriting.
/// Run it apart from those logs: another machine, another administrator.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[arg(long, env = "WITNESS_LISTEN", default_value = "127.0.0.1:8090")]
    listen: String,
    /// The witness's key and what it last cosigned for each log.
    #[arg(long, env = "WITNESS_DATA", default_value = "witness-data")]
    data: PathBuf,
    #[arg(long, env = "WITNESS_NAME", default_value = "witness.example/w1")]
    name: String,
    /// Verifier key of a log to witness (the key or a file with it). Repeat for several.
    #[arg(long = "log", env = "WITNESS_LOG", required = true)]
    logs: Vec<String>,
    /// Verifier key of a camera that keeps its key as a file (the key or a file with it):
    /// the newest link it sends is kept. Cameras admitted by their TPM need not be named.
    #[arg(long = "camera", env = "WITNESS_CAMERA")]
    cameras: Vec<String>,
    /// The certificate of a TPM maker (PEM or DER): the chips of its cameras can be tried.
    /// Repeat for several.
    #[arg(long = "tpm-ca", env = "WITNESS_TPM_CA")]
    tpm_makers: Vec<PathBuf>,
    /// Also write the witness's public key to this file.
    #[arg(long, env = "WITNESS_PUBLISH")]
    publish: Option<PathBuf>,
}

/// A 32-byte secret, created on first use and readable only by its owner.
fn seed(path: &Path) -> Result<[u8; 32]> {
    if !path.exists() {
        std::fs::create_dir_all(path.parent().context("a key path has a directory")?)?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(hex::encode(rand::random::<[u8; 32]>()).as_bytes())?;
    }
    hex::decode(std::fs::read_to_string(path)?.trim())?
        .try_into()
        .ok()
        .with_context(|| format!("{} is not a 32-byte key", path.display()))
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Cli::parse();
    let logs = args
        .logs
        .iter()
        .map(|k| {
            let text = if Path::new(k).is_file() {
                std::fs::read_to_string(k)?
            } else {
                k.clone()
            };
            VerifierKey::parse(&text).context("the log's verifier key")
        })
        .collect::<Result<Vec<_>>>()?;
    let signer = Cosigner::new(&args.name, seed(&args.data.join("witness.key"))?)?;
    let mut makers = Vec::new();
    for path in &args.tpm_makers {
        let file = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
        makers.extend(
            custody_core::tpm::certificates(&file)
                .with_context(|| format!("{} is not a certificate", path.display()))?,
        );
    }
    let cameras = args
        .cameras
        .iter()
        .map(|k| {
            let text = match Path::new(k).is_file() {
                true => std::fs::read_to_string(k)?,
                false => k.clone(),
            };
            CameraKey::parse(&text).context("a camera's verifier key")
        })
        .collect::<Result<Vec<_>>>()?;
    let witness = Witness::new(signer, logs, args.data.join("state"))?
        .with_tpm_makers(makers)
        .with_cameras(cameras);
    let key = witness.verifier().encode();
    std::fs::write(args.data.join("witness.pub"), &key)?;
    if let Some(path) = &args.publish {
        std::fs::write(path, &key)?;
    }
    println!("witness key: {key}");
    let listener = tokio::net::TcpListener::bind(&args.listen).await?;
    println!("listening on {}", args.listen);
    axum::serve(listener, router(Arc::new(witness))).await?;
    Ok(())
}
