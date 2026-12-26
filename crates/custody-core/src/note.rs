//! C2SP signed notes and tlog checkpoints, signed with Ed25519, and the `cosignature/v1`
//! that a witness adds to a checkpoint (C2SP `tlog-cosignature`).

use crate::merkle::Hash;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};

const ED25519: u8 = 0x01;
/// The signature type of a timestamped Ed25519 checkpoint cosignature.
const COSIGNATURE: u8 = 0x04;
pub(crate) const SIG_PREFIX: &str = "\u{2014} ";

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum NoteError {
    #[error("malformed verifier key")]
    Key,
    #[error("malformed signed note")]
    Note,
    #[error("no signature from the expected key")]
    Unsigned,
    #[error("signature does not verify")]
    BadSignature,
    #[error("malformed checkpoint")]
    Checkpoint,
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(|c: char| c.is_whitespace() || c == '+')
}

fn key_id(name: &str, kind: u8, public: &[u8; 32]) -> [u8; 4] {
    let mut h = Sha256::new();
    h.update(name.as_bytes());
    h.update([b'\n', kind]);
    h.update(public);
    let d = h.finalize();
    [d[0], d[1], d[2], d[3]]
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifierKey {
    name: String,
    key: VerifyingKey,
}

impl VerifierKey {
    /// `name+hexid+base64(0x01 || public key)`
    pub fn parse(s: &str) -> Result<Self, NoteError> {
        let (name, key) = parse_key(s, ED25519)?;
        Ok(Self { name, key })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn public_bytes(&self) -> [u8; 32] {
        self.key.to_bytes()
    }

    pub fn encode(&self) -> String {
        encode_key(&self.name, ED25519, &self.key)
    }

    /// Returns the signed text if this key signed it.
    pub fn open<'a>(&self, note: &'a str) -> Result<&'a str, NoteError> {
        let (text, signatures) = split(note)?;
        let id = key_id(&self.name, ED25519, &self.key.to_bytes());
        let data = signature_of(signatures, &self.name, id)?;
        let sig = Signature::from_slice(&data).map_err(|_| NoteError::BadSignature)?;
        self.key
            .verify_strict(text.as_bytes(), &sig)
            .map_err(|_| NoteError::BadSignature)?;
        Ok(text)
    }
}

fn parse_key(s: &str, kind: u8) -> Result<(String, VerifyingKey), NoteError> {
    let mut parts = s.trim().splitn(3, '+');
    let (Some(name), Some(id), Some(data)) = (parts.next(), parts.next(), parts.next()) else {
        return Err(NoteError::Key);
    };
    let data = B64.decode(data).map_err(|_| NoteError::Key)?;
    let Some((_, public)) = data.split_first().filter(|(k, _)| **k == kind) else {
        return Err(NoteError::Key);
    };
    let public: [u8; 32] = public.try_into().map_err(|_| NoteError::Key)?;
    if !valid_name(name) || id != hex::encode(key_id(name, kind, &public)) {
        return Err(NoteError::Key);
    }
    let key = VerifyingKey::from_bytes(&public).map_err(|_| NoteError::Key)?;
    Ok((name.to_string(), key))
}

fn encode_key(name: &str, kind: u8, key: &VerifyingKey) -> String {
    let public = key.to_bytes();
    let mut data = vec![kind];
    data.extend_from_slice(&public);
    format!(
        "{name}+{}+{}",
        hex::encode(key_id(name, kind, &public)),
        B64.encode(data)
    )
}

/// The signed text and the signature lines under it.
pub(crate) fn split(note: &str) -> Result<(&str, &str), NoteError> {
    let split = note.rfind("\n\n").ok_or(NoteError::Note)?;
    let (text, signatures) = (&note[..split + 1], &note[split + 2..]);
    if !signatures.ends_with('\n') {
        return Err(NoteError::Note);
    }
    Ok((text, signatures))
}

/// The bytes after the key id on the first line that names this key.
pub(crate) fn signature_of(
    signatures: &str,
    name: &str,
    id: [u8; 4],
) -> Result<Vec<u8>, NoteError> {
    for line in signatures.lines() {
        let rest = line.strip_prefix(SIG_PREFIX).ok_or(NoteError::Note)?;
        let (signer, data) = rest.split_once(' ').ok_or(NoteError::Note)?;
        let data = B64.decode(data).map_err(|_| NoteError::Note)?;
        if signer == name && data.len() >= 4 && data[..4] == id {
            return Ok(data[4..].to_vec());
        }
    }
    Err(NoteError::Unsigned)
}

fn cosigned_message(time: u64, text: &str) -> String {
    format!("cosignature/v1\ntime {time}\n{text}")
}

/// The public key of a witness.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WitnessKey {
    name: String,
    key: VerifyingKey,
}

impl WitnessKey {
    /// `name+hexid+base64(0x04 || public key)`
    pub fn parse(s: &str) -> Result<Self, NoteError> {
        let (name, key) = parse_key(s, COSIGNATURE)?;
        Ok(Self { name, key })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn encode(&self) -> String {
        encode_key(&self.name, COSIGNATURE, &self.key)
    }

    /// The text of a statement of the witness's own, apart from its cosignatures.
    pub fn open_statement<'a>(&self, note: &'a str) -> Result<&'a str, NoteError> {
        let (text, signatures) = split(note)?;
        let id = key_id(&self.name, COSIGNATURE, &self.key.to_bytes());
        let data = signature_of(signatures, &self.name, id)?;
        let sig = Signature::from_slice(&data).map_err(|_| NoteError::BadSignature)?;
        self.key
            .verify_strict(text.as_bytes(), &sig)
            .map_err(|_| NoteError::BadSignature)?;
        Ok(text)
    }

    /// The time, in seconds since 1970, at which this witness says it cosigned the note.
    pub fn verify(&self, note: &str) -> Result<u64, NoteError> {
        let (text, signatures) = split(note)?;
        let id = key_id(&self.name, COSIGNATURE, &self.key.to_bytes());
        let data = signature_of(signatures, &self.name, id)?;
        let (time, sig) = data.split_at_checked(8).ok_or(NoteError::BadSignature)?;
        let time = u64::from_be_bytes(time.try_into().map_err(|_| NoteError::BadSignature)?);
        let sig = Signature::from_slice(sig).map_err(|_| NoteError::BadSignature)?;
        self.key
            .verify_strict(cosigned_message(time, text).as_bytes(), &sig)
            .map_err(|_| NoteError::BadSignature)?;
        Ok(time)
    }
}

/// A witness's signing key.
pub struct Cosigner {
    name: String,
    key: SigningKey,
}

impl Cosigner {
    pub fn new(name: &str, seed: [u8; 32]) -> Result<Self, NoteError> {
        if !valid_name(name) {
            return Err(NoteError::Key);
        }
        Ok(Self {
            name: name.to_string(),
            key: SigningKey::from_bytes(&seed),
        })
    }

    pub fn verifier(&self) -> WitnessKey {
        WitnessKey {
            name: self.name.clone(),
            key: self.key.verifying_key(),
        }
    }

    /// Signs a statement of the witness's own. Its first line names what kind it is, and is
    /// never that of a cosignature.
    pub fn state(&self, text: &str) -> Result<String, NoteError> {
        if !text.ends_with('\n') || text.contains("\n\n") || text.starts_with("cosignature/") {
            return Err(NoteError::Note);
        }
        let id = key_id(
            &self.name,
            COSIGNATURE,
            &self.key.verifying_key().to_bytes(),
        );
        let mut data = id.to_vec();
        data.extend_from_slice(&self.key.sign(text.as_bytes()).to_bytes());
        Ok(format!(
            "{text}\n{SIG_PREFIX}{} {}\n",
            self.name,
            B64.encode(data)
        ))
    }

    /// The signature line to put under the checkpoint note.
    pub fn cosign(&self, note: &str, time: u64) -> Result<String, NoteError> {
        let (text, _) = split(note)?;
        let id = key_id(
            &self.name,
            COSIGNATURE,
            &self.key.verifying_key().to_bytes(),
        );
        let mut data = id.to_vec();
        data.extend_from_slice(&time.to_be_bytes());
        data.extend_from_slice(
            &self
                .key
                .sign(cosigned_message(time, text).as_bytes())
                .to_bytes(),
        );
        Ok(format!("{SIG_PREFIX}{} {}\n", self.name, B64.encode(data)))
    }
}

pub struct NoteSigner {
    name: String,
    key: SigningKey,
}

impl NoteSigner {
    pub fn new(name: &str, seed: [u8; 32]) -> Result<Self, NoteError> {
        if !valid_name(name) {
            return Err(NoteError::Key);
        }
        Ok(Self {
            name: name.to_string(),
            key: SigningKey::from_bytes(&seed),
        })
    }

    pub fn verifier(&self) -> VerifierKey {
        VerifierKey {
            name: self.name.clone(),
            key: self.key.verifying_key(),
        }
    }

    /// `text` must end with a newline and must not contain an empty line.
    pub fn sign(&self, text: &str) -> Result<String, NoteError> {
        if !text.ends_with('\n') || text.contains("\n\n") {
            return Err(NoteError::Note);
        }
        let public = self.key.verifying_key().to_bytes();
        let mut data = key_id(&self.name, ED25519, &public).to_vec();
        data.extend_from_slice(&self.key.sign(text.as_bytes()).to_bytes());
        Ok(format!(
            "{text}\n{SIG_PREFIX}{} {}\n",
            self.name,
            B64.encode(data)
        ))
    }

    pub fn checkpoint(&self, size: u64, root: &Hash) -> String {
        let cp = Checkpoint {
            origin: self.name.clone(),
            size,
            root: *root,
        };
        self.sign(&cp.text())
            .expect("a checkpoint is a well-formed note")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    pub origin: String,
    pub size: u64,
    pub root: Hash,
}

impl Checkpoint {
    pub fn text(&self) -> String {
        format!(
            "{}\n{}\n{}\n",
            self.origin,
            self.size,
            B64.encode(self.root)
        )
    }

    pub fn parse(text: &str) -> Result<Self, NoteError> {
        let mut lines = text.split_terminator('\n');
        let origin = lines
            .next()
            .filter(|l| !l.is_empty())
            .ok_or(NoteError::Checkpoint)?;
        let size = lines.next().ok_or(NoteError::Checkpoint)?;
        let canonical =
            size == "0" || (!size.starts_with('0') && size.bytes().all(|b| b.is_ascii_digit()));
        let size = size
            .parse()
            .ok()
            .filter(|_| canonical)
            .ok_or(NoteError::Checkpoint)?;
        let root = B64
            .decode(lines.next().ok_or(NoteError::Checkpoint)?)
            .map_err(|_| NoteError::Checkpoint)?;
        let root = root.try_into().map_err(|_| NoteError::Checkpoint)?;
        Ok(Self {
            origin: origin.to_string(),
            size,
            root,
        })
    }

    /// Checks the signature and that the origin is the key's own log.
    pub fn open(note: &str, key: &VerifierKey) -> Result<Self, NoteError> {
        let cp = Self::parse(key.open(note)?)?;
        if cp.origin != key.name() {
            return Err(NoteError::Checkpoint);
        }
        Ok(cp)
    }
}
