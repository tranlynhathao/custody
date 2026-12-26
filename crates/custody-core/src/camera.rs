//! What a camera signs while it records. Each second of footage gets a link: its size and hash
//! and the hash of the link before, signed with a key of the device. A link is a signed note.
//! A second that is dropped, moved, replaced or signed by another key breaks the chain.
//!
//! The key is either a file, or one that never leaves the TPM of the camera. A TPM signs a link
//! by attesting its own clock with the link's hash beside it, so each second of such a camera
//! also says how long the chip had been running.

use crate::note::{self, NoteSigner, VerifierKey, SIG_PREFIX};
use crate::tpm::{Attest, Attested, Clock};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const HEADER: &str = "custody-camera/v1\n";
/// The signature type of a TPM's time attestation: C2SP signed note gives 0xff and a name to
/// types of one's own.
const TPM_TYPE: &[u8] = b"\xfftpm2-time/v1\n";
/// How far the camera's clock may stray from the TPM's between two readings: two seconds and
/// 15 %, since TPM clocks are allowed to be rough.
const SLACK_MS: u64 = 2000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Link {
    /// Chosen by the camera when it starts, so that links of two recordings cannot be mixed.
    pub recording: String,
    pub seq: u32,
    /// Milliseconds since 1970 by the camera's own clock, when this second was cut.
    pub time_ms: u64,
    pub size: u64,
    /// SHA-256 of the footage of this second.
    pub sha256: String,
    /// SHA-256 of the signed link before this one; absent on the first.
    pub prev: Option<String>,
    /// The camera was stopped here: an empty link that closes the recording. Without it the
    /// recording was cut off.
    pub last: bool,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// The public key of a camera.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraKey {
    /// An Ed25519 key that the camera keeps as a file.
    File(VerifierKey),
    /// An ECDSA P-256 key inside a TPM.
    Tpm { name: String, point: [u8; 65] },
}

fn tpm_data(point: &[u8; 65]) -> Vec<u8> {
    [TPM_TYPE, point].concat()
}

fn tpm_id(name: &str, point: &[u8; 65]) -> [u8; 4] {
    let mut h = Sha256::new();
    h.update(name.as_bytes());
    h.update(b"\n");
    h.update(tpm_data(point));
    let d = h.finalize();
    [d[0], d[1], d[2], d[3]]
}

impl CameraKey {
    /// `name+hexid+base64(type || public key)`, for either kind.
    pub fn parse(s: &str) -> Option<Self> {
        if let Ok(key) = VerifierKey::parse(s) {
            return Some(Self::File(key));
        }
        let mut parts = s.trim().splitn(3, '+');
        let (name, id, data) = (parts.next()?, parts.next()?, parts.next()?);
        let data = B64.decode(data).ok()?;
        let point: [u8; 65] = data.strip_prefix(TPM_TYPE)?.try_into().ok()?;
        let good = note::valid_name(name)
            && id == hex::encode(tpm_id(name, &point))
            && p256::ecdsa::VerifyingKey::from_sec1_bytes(&point).is_ok();
        good.then(|| Self::Tpm {
            name: name.to_string(),
            point,
        })
    }

    pub fn encode(&self) -> String {
        match self {
            Self::File(key) => key.encode(),
            Self::Tpm { name, point } => format!(
                "{name}+{}+{}",
                hex::encode(tpm_id(name, point)),
                B64.encode(tpm_data(point))
            ),
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::File(key) => key.name(),
            Self::Tpm { name, .. } => name,
        }
    }

    /// The signed text, and the TPM's clock if a TPM signed.
    fn open<'a>(&self, signed: &'a str) -> Option<(&'a str, Option<Clock>)> {
        match self {
            Self::File(key) => Some((key.open(signed).ok()?, None)),
            Self::Tpm { name, point } => {
                let (text, signatures) = note::split(signed).ok()?;
                let data = note::signature_of(signatures, name, tpm_id(name, point)).ok()?;
                let (length, data) = data.split_at_checked(2)?;
                let length = u16::from_be_bytes(length.try_into().ok()?);
                let (attest, signature) = data.split_at_checked(length.into())?;
                if !crate::tpm::signed(point, attest, signature) {
                    return None;
                }
                let attest = Attest::parse(attest)?;
                let bound = attest.attested == Attested::Time
                    && attest.extra == Sha256::digest(text.as_bytes()).as_slice();
                bound.then_some((text, Some(attest.clock)))
            }
        }
    }
}

/// The note of a link signed by a TPM: `attest` is its time attestation over the SHA-256 of
/// `text`, `signature` the two numbers of the ECDSA signature on it.
pub fn tpm_note(
    key: &CameraKey,
    text: &str,
    attest: &[u8],
    signature: &[u8; 64],
) -> Option<String> {
    let CameraKey::Tpm { name, point } = key else {
        return None;
    };
    let mut data = tpm_id(name, point).to_vec();
    data.extend_from_slice(&u16::try_from(attest.len()).ok()?.to_be_bytes());
    data.extend_from_slice(attest);
    data.extend_from_slice(signature);
    Some(format!("{text}\n{SIG_PREFIX}{name} {}\n", B64.encode(data)))
}

impl Link {
    /// What is signed.
    pub fn text(&self) -> String {
        let line = serde_json::to_string(self).expect("a link has only strings and integers");
        format!("{HEADER}{line}\n")
    }

    /// Signed with a key kept as a file.
    pub fn sign(&self, camera: &NoteSigner) -> String {
        camera
            .sign(&self.text())
            .expect("one line is a well-formed note")
    }

    /// Accepts only a note signed by `camera`, in the exact encoding.
    pub fn open(signed: &str, camera: &CameraKey) -> Option<(Self, Option<Clock>)> {
        let (text, clock) = camera.open(signed)?;
        let line = text.strip_prefix(HEADER)?.strip_suffix('\n')?;
        let link: Self = serde_json::from_str(line).ok()?;
        (serde_json::to_string(&link).ok()? == line).then_some((link, clock))
    }
}

/// The camera's clock and its TPM's at one moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reading {
    pub time_ms: u64,
    pub clock: u64,
    pub resets: u32,
}

/// Why two readings in one recording cannot both be true, if they cannot.
fn apart(before: (u64, Clock), after: (u64, Clock)) -> Option<String> {
    let ((then, a), (now, b)) = (before, after);
    if (a.resets, a.restarts) != (b.resets, b.restarts) || b.clock < a.clock {
        return Some("the TPM started again in the middle of the recording".into());
    }
    let (wall, chip) = (i128::from(now) - i128::from(then), b.clock - a.clock);
    let off = wall - i128::from(chip);
    (off.unsigned_abs() > u128::from(SLACK_MS + chip / 100 * 15)).then(|| {
        format!(
            "the camera's clock moved {} s while its TPM counted {} s",
            wall / 1000,
            chip / 1000
        )
    })
}

/// What the first reading of a recording says against an earlier one.
#[derive(Debug, PartialEq, Eq)]
pub enum Since {
    Kept,
    TurnedBack(String),
    /// The TPM's clock is behind the earlier reading: it lost power or was cleared, or this
    /// recording is the older of the two.
    Unknown,
}

/// Whether the camera's clock was turned back since an earlier reading.
pub fn since(earlier: Reading, now: Reading) -> Since {
    if now.clock < earlier.clock {
        return Since::Unknown;
    }
    // The TPM counts only while powered, so at least this much time has passed.
    let passed = now.clock - earlier.clock;
    let at_least = earlier.time_ms.saturating_add(passed - passed / 100 * 15);
    if now.time_ms.saturating_add(SLACK_MS) >= at_least {
        return Since::Kept;
    }
    Since::TurnedBack(format!(
        "the camera's clock was turned back by at least {} s since the service last saw it",
        (at_least - now.time_ms) / 1000
    ))
}

/// A recording as far as its links have been checked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Chain {
    pub recording: String,
    /// How many links, the closing one included.
    pub links: u32,
    pub bytes: u64,
    /// The camera closed it.
    pub closed: bool,
    /// SHA-256 of the newest signed link.
    pub head: String,
    /// The camera's clock at the first and the newest link.
    pub from_ms: u64,
    pub to_ms: u64,
    /// What the TPM's clock said at the first and the newest link taken by this value.
    pub first: Option<Reading>,
    pub newest_clock: Option<(u64, Clock)>,
    /// A clock that did not keep with the TPM's, and whether the TPM had lost power unwarned.
    pub disagrees: Option<String>,
    pub unsafe_clock: bool,
}

impl Chain {
    /// The links that carry footage.
    pub fn seconds(&self) -> u32 {
        self.links - u32::from(self.closed)
    }

    /// Takes the next link, or says why it is not the next one. A clock that disagrees does
    /// not refuse the footage; it is remembered.
    pub fn push(&mut self, signed: &str, camera: &CameraKey) -> Result<Link, &'static str> {
        let (link, clock) = Link::open(signed, camera).ok_or("is not signed by this camera")?;
        if self.closed {
            return Err("comes after the camera closed the recording");
        }
        if self.links > 0 && link.recording != self.recording {
            return Err("belongs to another recording");
        }
        if link.seq != self.links {
            return Err("is out of order: a second is missing or was moved");
        }
        let expected = (self.links > 0).then_some(self.head.as_str());
        if link.prev.as_deref() != expected {
            return Err("does not follow the link before it");
        }
        if link.last != (link.size == 0) {
            return Err("closes the recording with footage, or is empty without closing it");
        }
        if self.links == 0 {
            self.recording = link.recording.clone();
            self.from_ms = link.time_ms;
        }
        if let Some(clock) = clock {
            self.first.get_or_insert(Reading {
                time_ms: link.time_ms,
                clock: clock.clock,
                resets: clock.resets,
            });
            self.unsafe_clock |= !clock.safe;
            if let (None, Some(before)) = (&self.disagrees, self.newest_clock) {
                self.disagrees = apart(before, (link.time_ms, clock));
            }
            self.newest_clock = Some((link.time_ms, clock));
        }
        self.links += 1;
        self.bytes = self.bytes.saturating_add(link.size);
        self.closed = link.last;
        self.head = sha256_hex(signed.as_bytes());
        self.to_ms = link.time_ms;
        Ok(link)
    }

    /// The newest reading this value has seen.
    pub fn newest(&self) -> Option<Reading> {
        self.newest_clock.map(|(time_ms, clock)| Reading {
            time_ms,
            clock: clock.clock,
            resets: clock.resets,
        })
    }
}

/// Hashes a file in the pieces its links name, as it is read.
pub struct Pieces {
    sizes: std::collections::VecDeque<u64>,
    left: u64,
    hasher: Sha256,
    hashes: Vec<String>,
}

impl Pieces {
    pub fn new(sizes: &[u64]) -> Self {
        let mut sizes: std::collections::VecDeque<u64> = sizes.iter().copied().collect();
        let left = sizes.pop_front().unwrap_or(0);
        Self {
            sizes,
            left,
            hasher: Sha256::new(),
            hashes: Vec::new(),
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            while self.left == 0 {
                match self.sizes.pop_front() {
                    Some(next) => {
                        self.close();
                        self.left = next;
                    }
                    // More bytes than the links speak of: they belong to the last piece, whose
                    // hash then cannot match.
                    None => self.left = u64::MAX,
                }
            }
            let take = data.len().min(self.left.min(usize::MAX as u64) as usize);
            self.hasher.update(&data[..take]);
            self.left -= take as u64;
            data = &data[take..];
        }
    }

    fn close(&mut self) {
        let done = std::mem::take(&mut self.hasher);
        self.hashes.push(hex::encode(done.finalize()));
    }

    /// The hash of each piece that was reached.
    pub fn finish(mut self) -> Vec<String> {
        self.close();
        // Pieces the file did not reach hash as empty, which only an empty piece matches.
        while self.sizes.pop_front().is_some() {
            self.close();
        }
        self.hashes
    }
}
