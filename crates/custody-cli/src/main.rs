use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use custody_core::bundle::{
    chunk_sizes, piece_sizes, valid_id, verify, Bundle, Options, Report, Status,
};
use custody_core::camera::Pieces;
use custody_core::content::{ContentDigest, ContentHasher, CHUNK_SIZE};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(version, about = "Check evidence bundles without the service")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check a bundle directory. Exit status: 0 sound, 1 a check failed, 2 unreadable.
    Verify {
        bundle: PathBuf,
        /// Verifier key of the log, obtained independently of the bundle (the key or a file with it).
        #[arg(long)]
        key: Option<String>,
        /// Verifier key of a witness that must have cosigned the checkpoint (the key or a file
        /// with it). Repeat to require several.
        #[arg(long)]
        witness: Vec<String>,
        /// Require this many of the witnesses instead of every one.
        #[arg(long, requires = "witness")]
        quorum: Option<usize>,
        /// Verifier key of a camera you trust (the key or a file with it). Repeat for several.
        #[arg(long)]
        camera: Vec<String>,
        /// The certificate of a TPM maker you trust (PEM or DER): the chip of a camera that has
        /// one is checked against it. Repeat for several.
        #[arg(long)]
        tpm_ca: Vec<PathBuf>,
        /// A signed link the camera sent elsewhere, as a witness serves it: the bundle must
        /// have it. Repeat for several.
        #[arg(long)]
        heard: Vec<PathBuf>,
        /// A checkpoint saved earlier: the bundle's log must extend it.
        #[arg(long)]
        seen: Option<PathBuf>,
        /// Save the bundle's checkpoint here if every check passes.
        #[arg(long)]
        save_checkpoint: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Print the content root of files.
    Hash { files: Vec<PathBuf> },
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(2)
        }
    }
}

fn hash_file(path: &Path, chunk_size: u32) -> Result<ContentDigest> {
    let mut hasher = ContentHasher::new(chunk_size).context("chunk size out of range")?;
    let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut buf = vec![0; 1 << 16];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(hasher.finish());
        }
        hasher.update(&buf[..n]);
    }
}

fn hash_pieces(path: &Path, sizes: &[u64]) -> Result<Vec<String>> {
    let mut pieces = Pieces::new(sizes);
    let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut buf = vec![0; 1 << 16];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(pieces.finish());
        }
        pieces.update(&buf[..n]);
    }
}

/// Hashes every regular file under `content/`. Links are refused so that a bundle cannot read outside itself.
fn hash_contents(
    dir: &Path,
    sizes: &BTreeMap<String, u32>,
) -> Result<BTreeMap<String, ContentDigest>> {
    let mut found = BTreeMap::new();
    let content = dir.join("content");
    if !content.exists() {
        return Ok(found);
    }
    if !fs::symlink_metadata(&content)?.is_dir() {
        bail!("content is not a directory");
    }
    for entry in fs::read_dir(content)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !entry.file_type()?.is_file() || !valid_id(&name) {
            bail!("unexpected object in content/: {name:?}");
        }
        let size = sizes.get(&name).copied().unwrap_or(CHUNK_SIZE);
        // A chunk size out of range is reported by the verifier as a mismatch.
        let digest = hash_file(
            &entry.path(),
            if ContentHasher::new(size).is_some() {
                size
            } else {
                CHUNK_SIZE
            },
        )?;
        found.insert(name, digest);
    }
    Ok(found)
}

fn print(report: &Report) {
    for f in &report.findings {
        let mark = match f.status {
            Status::Pass => "ok  ",
            Status::Note => "note",
            Status::Fail => "FAIL",
        };
        println!("{mark}  {:<22} {}", f.check, f.detail);
    }
    println!(
        "{}",
        if report.ok() {
            "VERIFIED"
        } else {
            "NOT VERIFIED"
        }
    );
}

fn key_or_file(key: &str) -> Result<String> {
    Ok(if Path::new(key).is_file() {
        fs::read_to_string(key)?.trim().to_string()
    } else {
        key.to_string()
    })
}

fn run(cli: Cli) -> Result<bool> {
    match cli.command {
        Command::Hash { files } => {
            for path in files {
                let d = hash_file(&path, CHUNK_SIZE)?;
                let root: String = d.root.iter().map(|b| format!("{b:02x}")).collect();
                println!("{root}  {}  {}", d.size, path.display());
            }
            Ok(true)
        }
        Command::Verify {
            bundle: dir,
            key,
            witness,
            quorum,
            camera,
            tpm_ca,
            heard,
            seen,
            save_checkpoint,
            json,
        } => {
            let text = fs::read(dir.join("bundle.json"))
                .with_context(|| format!("no bundle.json in {}", dir.display()))?;
            let bundle: Bundle = serde_json::from_slice(&text).context("bundle.json")?;
            let key = key.map(|k| key_or_file(&k)).transpose()?;
            let witnesses = witness
                .iter()
                .map(|k| key_or_file(k))
                .collect::<Result<Vec<_>>>()?;
            let seen = seen
                .map(fs::read_to_string)
                .transpose()
                .context("earlier checkpoint")?;
            let contents = hash_contents(&dir, &chunk_sizes(&bundle))?;
            let cameras = camera
                .iter()
                .map(|k| key_or_file(k))
                .collect::<Result<Vec<_>>>()?;
            let mut tpm_makers = Vec::new();
            for path in tpm_ca {
                let file = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
                tpm_makers.extend(
                    custody_core::tpm::certificates(&file)
                        .with_context(|| format!("{} is not a certificate", path.display()))?,
                );
            }
            let heard = heard
                .iter()
                .map(|p| fs::read_to_string(p).with_context(|| format!("read {}", p.display())))
                .collect::<Result<Vec<_>>>()?;
            // Only files whose names passed the check of content/ are opened again.
            let mut pieces = BTreeMap::new();
            for (item, sizes) in piece_sizes(&bundle) {
                if contents.contains_key(&item) {
                    pieces.insert(
                        item.clone(),
                        hash_pieces(&dir.join("content").join(&item), &sizes)?,
                    );
                }
            }
            let report = verify(
                &bundle,
                &contents,
                &Options {
                    pinned_key: key.as_deref(),
                    seen_checkpoint: seen.as_deref(),
                    witnesses: &witnesses,
                    quorum,
                    cameras: &cameras,
                    tpm_makers: &tpm_makers,
                    heard: &heard,
                    pieces: Some(&pieces),
                },
            );
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print(&report);
            }
            if let (true, Some(path)) = (report.ok(), save_checkpoint) {
                fs::write(path, &bundle.checkpoint)?;
            }
            Ok(report.ok())
        }
    }
}
