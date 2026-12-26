use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use custody_core::note::{NoteSigner, VerifierKey};
use custody_server::auth::{Auth, DevIssuer};
use custody_server::retention::Retention;
use custody_server::{router, App, Config};
use object_store::aws::AmazonS3Builder;
use object_store::local::LocalFileSystem;
use object_store::ObjectStore;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the service.
    Serve(Box<Serve>),
    /// Create the log key if there is none and write the public key where a witness can read it.
    Keys {
        #[arg(long, env = "CUSTODY_DATA", default_value = "data")]
        data: PathBuf,
        #[arg(long, env = "CUSTODY_ORIGIN", default_value = "custody.example/log")]
        origin: String,
        #[arg(long)]
        public: PathBuf,
    },
    /// Print a sign-in token from the local test issuer. Not for real use.
    DevToken {
        #[arg(long, env = "CUSTODY_DATA", default_value = "data")]
        data: PathBuf,
        #[arg(long)]
        user: String,
        #[arg(long = "role")]
        roles: Vec<String>,
        #[arg(long, default_value_t = 8)]
        hours: i64,
    },
}

#[derive(clap::Args)]
struct Serve {
    #[arg(long, env = "CUSTODY_LISTEN", default_value = "127.0.0.1:8080")]
    listen: String,
    #[arg(long, env = "DATABASE_URL")]
    database_url: String,
    /// Keys and the last checkpoint.
    #[arg(long, env = "CUSTODY_DATA", default_value = "data")]
    data: PathBuf,
    /// `s3://bucket` or a directory. S3 takes its endpoint and keys from the usual AWS variables.
    #[arg(long, env = "CUSTODY_STORE", default_value = "data/store")]
    store: String,
    #[arg(long, env = "CUSTODY_ORIGIN", default_value = "custody.example/log")]
    origin: String,
    /// The identity provider. Without it the local test issuer is used.
    #[arg(long, env = "CUSTODY_OIDC_ISSUER", requires = "jwks")]
    issuer: Option<String>,
    #[arg(long, env = "CUSTODY_OIDC_JWKS", requires = "issuer")]
    jwks: Option<String>,
    #[arg(long, env = "CUSTODY_OIDC_AUDIENCE", default_value = DevIssuer::AUDIENCE)]
    audience: String,
    #[arg(long, env = "CUSTODY_RETENTION")]
    retention: Option<String>,
    /// Start once although the saved checkpoint is gone (a restored database, a lost disk).
    #[arg(long)]
    accept_missing_checkpoint: bool,
    #[arg(long, env = "CUSTODY_MAX_UPLOAD", default_value_t = 20 << 30)]
    max_upload: u64,
    /// A witness that cosigns checkpoints, as `URL VERIFIER_KEY`. Repeat for several.
    #[arg(long = "witness", env = "CUSTODY_WITNESS")]
    witnesses: Vec<String>,
    /// The verifier key of a camera whose signed recordings are accepted (the key or a file
    /// with it). Repeat for several.
    #[arg(long = "camera", env = "CUSTODY_CAMERA")]
    cameras: Vec<String>,
    /// The certificate of a TPM maker (PEM or DER): cameras whose TPM it certified can be
    /// enrolled. Repeat for several.
    #[arg(long = "tpm-ca", env = "CUSTODY_TPM_CA")]
    tpm_makers: Vec<PathBuf>,
    /// `whisper-cli` of whisper.cpp, to write out what is said in a video for the person who
    /// takes out sound. Needs --whisper-model.
    #[arg(long, env = "CUSTODY_WHISPER", requires = "whisper_model")]
    whisper: Option<PathBuf>,
    /// A model for it, such as ggml-base.en.bin.
    #[arg(long, env = "CUSTODY_WHISPER_MODEL", requires = "whisper")]
    whisper_model: Option<PathBuf>,
    /// How many witnesses must have signed what is exported; all of them unless given.
    #[arg(long, env = "CUSTODY_WITNESS_QUORUM")]
    witness_quorum: Option<usize>,
}

/// A 32-byte secret, created on first use and readable only by its owner.
fn seed(path: &Path) -> Result<[u8; 32]> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if !path.exists() {
        std::fs::create_dir_all(path.parent().context("a key path has a directory")?)?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(hex::encode(rand::random::<[u8; 32]>()).as_bytes())?;
    }
    let text = std::fs::read_to_string(path)?;
    hex::decode(text.trim())?
        .try_into()
        .ok()
        .with_context(|| format!("{} is not a 32-byte key", path.display()))
}

fn store(spec: &str) -> Result<Arc<dyn ObjectStore>> {
    if let Some(bucket) = spec.strip_prefix("s3://") {
        return Ok(Arc::new(
            AmazonS3Builder::from_env()
                .with_bucket_name(bucket)
                .build()?,
        ));
    }
    if spec.contains("://") {
        bail!("the store is s3://bucket or a directory");
    }
    std::fs::create_dir_all(spec)?;
    Ok(Arc::new(LocalFileSystem::new_with_prefix(spec)?))
}

async fn serve(args: Serve) -> Result<()> {
    let signer = NoteSigner::new(&args.origin, seed(&args.data.join("log.key"))?)?;
    let auth = match (&args.issuer, &args.jwks) {
        (Some(issuer), Some(jwks)) => Auth::load(issuer, &args.audience, jwks).await?,
        _ => {
            tracing::warn!(
                "no identity provider is set: tokens of the local test issuer are accepted"
            );
            let issuer = DevIssuer {
                seed: seed(&args.data.join("dev-issuer.key"))?,
            };
            Auth::with_keys(DevIssuer::ISSUER, &args.audience, issuer.jwks())
        }
    };
    let retention = match &args.retention {
        Some(text) => Retention::parse(text).context("retention is kind=days,kind=keep")?,
        None => Retention::default(),
    };
    let witnesses = args
        .witnesses
        .iter()
        .map(|w| {
            let (url, key) = w
                .split_once(' ')
                .context("a witness is `URL VERIFIER_KEY`")?;
            // The key itself, or a file that holds it.
            let key = key.trim();
            let key = match Path::new(key).is_file() {
                true => std::fs::read_to_string(key)?.trim().to_string(),
                false => key.to_string(),
            };
            Ok((url.to_string(), key))
        })
        .collect::<Result<Vec<_>>>()?;
    let cameras = args
        .cameras
        .iter()
        .map(|key| {
            let key = match Path::new(key.trim()).is_file() {
                true => std::fs::read_to_string(key.trim())?,
                false => key.clone(),
            };
            // A camera with a TPM is enrolled, not named here: the service must see its chip.
            let key = VerifierKey::parse(&key).context("a camera is a verifier key")?;
            Ok(key.encode())
        })
        .collect::<Result<Vec<_>>>()?;
    let mut tpm_makers = Vec::new();
    for path in &args.tpm_makers {
        let file = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
        tpm_makers.extend(
            custody_core::tpm::certificates(&file)
                .with_context(|| format!("{} is not a certificate", path.display()))?,
        );
    }
    tracing::info!("log key: {}", signer.verifier().encode());
    std::fs::write(args.data.join("log.pub"), signer.verifier().encode())?;
    let app = App::new(Config {
        database_url: args.database_url,
        store: store(&args.store)?,
        auth,
        signer,
        anchor: Some(args.data.join("checkpoint")),
        accept_missing_checkpoint: args.accept_missing_checkpoint,
        retention,
        max_upload: args.max_upload,
        witnesses,
        witness_quorum: args.witness_quorum,
        cameras,
        tpm_makers,
        transcriber: match (args.whisper, args.whisper_model) {
            (Some(program), Some(model)) => {
                for path in [&program, &model] {
                    anyhow::ensure!(path.is_file(), "{} is not a file", path.display());
                }
                // Absolute, so that the confined process is granted what it opens.
                Some(custody_video::speech::Transcriber {
                    program: program.canonicalize()?,
                    model: model.canonicalize()?,
                })
            }
            _ => None,
        },
    })
    .await?;
    tokio::spawn(app.clone().keep_house(std::time::Duration::from_secs(10)));
    tokio::spawn(
        app.clone()
            .keep_witnessed(std::time::Duration::from_secs(10)),
    );
    let listener = tokio::net::TcpListener::bind(&args.listen).await?;
    tracing::info!("listening on {}", args.listen);
    axum::serve(listener, router(app))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Serve(args) => {
            tracing_subscriber::fmt().init();
            serve(*args).await
        }
        Command::Keys {
            data,
            origin,
            public,
        } => {
            let signer = NoteSigner::new(&origin, seed(&data.join("log.key"))?)?;
            std::fs::write(public.join("log.pub"), signer.verifier().encode())?;
            Ok(())
        }
        Command::DevToken {
            data,
            user,
            roles,
            hours,
        } => {
            let issuer = DevIssuer {
                seed: seed(&data.join("dev-issuer.key"))?,
            };
            let roles: Vec<&str> = roles.iter().map(String::as_str).collect();
            println!("{}", issuer.token(&user, &roles, hours * 3600)?);
            Ok(())
        }
    }
}
