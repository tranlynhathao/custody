//! A camera key that never leaves the TPM of the camera, through the `tpm2-tools` programs.
//! The keys are primary keys of the endorsement hierarchy: the TPM derives the same ones from
//! its own seed every time, so nothing secret is ever written down.
//!
//! The TPM's endorsement password is assumed empty, as it is until someone sets it.

use anyhow::{ensure, Context, Result};
use custody_core::camera::{tpm_note, CameraKey, Link};
use custody_core::tpm::{signature, Public};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Where the maker leaves the endorsement certificate of the RSA 2048 key (TCG EK profile).
const EK_CERTIFICATE: &str = "0x01c00002";
/// Made in the TPM, cannot leave it, and signs nothing that imitates what only the TPM writes.
const KEPT: &str = "fixedtpm|fixedparent|sensitivedataorigin|userwithauth|restricted|sign";

pub struct Tpm {
    /// How `tpm2-tools` reaches the TPM, such as `device:/dev/tpmrm0`.
    tcti: String,
    work: PathBuf,
}

impl Drop for Tpm {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.work);
    }
}

impl Tpm {
    pub fn open(tcti: &str) -> Result<Self> {
        let work = std::env::temp_dir().join(format!(
            "custody-tpm-{}",
            hex::encode(rand::random::<[u8; 8]>())
        ));
        std::fs::create_dir(&work)?;
        Ok(Self {
            tcti: tcti.to_string(),
            work,
        })
    }

    fn file(&self, name: &str) -> PathBuf {
        self.work.join(name)
    }

    fn read(&self, name: &str) -> Result<Vec<u8>> {
        std::fs::read(self.file(name)).with_context(|| format!("the TPM wrote no {name}"))
    }

    fn command(&self, tool: &str, args: &[&str]) -> Result<()> {
        let out = Command::new(tool)
            .args(args)
            .current_dir(&self.work)
            .env("TPM2TOOLS_TCTI", &self.tcti)
            .output()
            .with_context(|| format!("run {tool} (from tpm2-tools)"))?;
        ensure!(
            out.status.success(),
            "{tool} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        Ok(())
    }

    /// Runs one command and frees the slots it used: a TPM holds only a few loaded keys.
    fn run(&self, tool: &str, args: &[&str]) -> Result<()> {
        let done = self.command(tool, args);
        self.command("tpm2_flushcontext", &["-t"])?;
        done
    }

    /// Derives a key and returns its public area.
    fn key(&self, name: &str, attributes: &str) -> Result<Vec<u8>> {
        let (context, public) = (format!("{name}.ctx"), format!("{name}.pub"));
        self.run(
            "tpm2_createprimary",
            &[
                "-C",
                "e",
                "-G",
                "ecc256:ecdsa-sha256:null",
                "-a",
                attributes,
                "-c",
                &context,
            ],
        )?;
        self.run("tpm2_readpublic", &["-c", &context, "-o", &public])?;
        let area = self.read(&public)?;
        // A TPM2B_PUBLIC: two bytes of length before the area.
        Ok(area.get(2..).context("a public area")?.to_vec())
    }

    /// The camera's signing key.
    pub fn camera(&self) -> Result<Vec<u8>> {
        // Apart from the attestation key only in this attribute, which gives it its own key.
        self.key("camera", &format!("{KEPT}|noda"))
    }

    pub fn attestation(&self) -> Result<Vec<u8>> {
        self.key("attestation", KEPT)
    }

    pub fn point(area: &[u8]) -> Result<[u8; 65]> {
        Ok(Public::parse(area).context("an ECDSA P-256 key")?.point)
    }

    /// The camera's signature over the TPM's clock and `data` beside it.
    pub fn time(&self, data: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
        let digest = hex::encode(Sha256::digest(data));
        self.run(
            "tpm2_gettime",
            &[
                "-c",
                "camera.ctx",
                "-g",
                "sha256",
                "-s",
                "ecdsa",
                "-q",
                &digest,
                "--attestation",
                "time",
                "-o",
                "time.sig",
            ],
        )?;
        Ok((self.read("time")?, self.read("time.sig")?))
    }

    /// The attestation key's statement that the camera's key is in this TPM.
    pub fn certify(&self) -> Result<(Vec<u8>, Vec<u8>)> {
        self.run(
            "tpm2_certify",
            &[
                "-c",
                "camera.ctx",
                "-C",
                "attestation.ctx",
                "-g",
                "sha256",
                "-o",
                "certify",
                "-s",
                "certify.sig",
            ],
        )?;
        Ok((self.read("certify")?, self.read("certify.sig")?))
    }

    /// Makes the endorsement key and returns the certificate its maker left for it.
    pub fn endorsement(&self) -> Result<Vec<u8>> {
        self.run(
            "tpm2_createek",
            &["-c", "ek.ctx", "-G", "rsa", "-u", "ek.pub"],
        )?;
        self.run("tpm2_nvread", &["-C", "o", EK_CERTIFICATE, "-o", "ek.der"])
            .context("the TPM holds no endorsement certificate")?;
        self.read("ek.der")
    }

    /// Opens a secret that the service sealed to the endorsement key for the attestation key.
    pub fn activate(&self, credential: &[u8]) -> Result<Vec<u8>> {
        std::fs::write(self.file("credential"), credential)?;
        self.command(
            "tpm2_startauthsession",
            &["--policy-session", "-S", "session"],
        )?;
        // The endorsement key is used under its own policy: the endorsement password.
        let opened = self
            .command("tpm2_policysecret", &["-S", "session", "-c", "e"])
            .and_then(|()| {
                self.command(
                    "tpm2_activatecredential",
                    &[
                        "-c",
                        "attestation.ctx",
                        "-C",
                        "ek.ctx",
                        "-i",
                        "credential",
                        "-o",
                        "secret",
                        "-P",
                        "session:session",
                    ],
                )
            });
        self.command("tpm2_flushcontext", &["session"])?;
        self.command("tpm2_flushcontext", &["-t"])?;
        opened?;
        self.read("secret")
    }

    pub fn sign(&self, key: &CameraKey, link: &Link) -> Result<String> {
        let text = link.text();
        let (attest, made) = self.time(text.as_bytes())?;
        let made = signature(&made).context("an ECDSA signature")?;
        tpm_note(key, &text, &attest, &made).context("a key in a TPM")
    }
}

/// What a camera with a TPM keeps as its key file: where its TPM is and which key to expect.
pub fn write_key_file(path: &Path, tcti: &str, key: &str) -> Result<()> {
    std::fs::write(path, format!("tpm2\n{tcti}\n{key}\n"))
        .with_context(|| format!("write {}", path.display()))
}

/// The TPM and the key named by such a file.
pub fn from_key_file(text: &str) -> Result<(Tpm, CameraKey)> {
    let mut lines = text.lines().skip(1);
    let (tcti, key) = (
        lines.next().context("not a camera key")?,
        lines.next().context("not a camera key")?,
    );
    let key = CameraKey::parse(key).context("not a camera key")?;
    let tpm = Tpm::open(tcti)?;
    let CameraKey::Tpm { point, .. } = &key else {
        anyhow::bail!("not a key of a TPM");
    };
    ensure!(
        Tpm::point(&tpm.camera()?)? == *point,
        "this TPM does not hold the key of the key file"
    );
    Ok((tpm, key))
}
