//! What a camera signs while it records. Each second of footage gets a link: its size and hash
//! and the hash of the link before, signed with a key of the device. A link is a signed note.
//! A second that is dropped, moved, replaced or signed by another key breaks the chain.

use crate::note::{NoteSigner, VerifierKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const HEADER: &str = "custody-camera/v1\n";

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

impl Link {
    pub fn sign(&self, camera: &NoteSigner) -> String {
        let line = serde_json::to_string(self).expect("a link has only strings and integers");
        camera
            .sign(&format!("{HEADER}{line}\n"))
            .expect("one line is a well-formed note")
    }

    /// Accepts only a note signed by `camera`, in the exact encoding.
    pub fn open(note: &str, camera: &VerifierKey) -> Option<Self> {
        let text = camera.open(note).ok()?;
        let line = text.strip_prefix(HEADER)?.strip_suffix('\n')?;
        let link: Self = serde_json::from_str(line).ok()?;
        (serde_json::to_string(&link).ok()? == line).then_some(link)
    }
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
}

impl Chain {
    /// The links that carry footage.
    pub fn seconds(&self) -> u32 {
        self.links - u32::from(self.closed)
    }

    /// Takes the next link, or says why it is not the next one.
    pub fn push(&mut self, note: &str, camera: &VerifierKey) -> Result<Link, &'static str> {
        let link = Link::open(note, camera).ok_or("is not signed by this camera")?;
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
        self.links += 1;
        self.bytes = self.bytes.saturating_add(link.size);
        self.closed = link.last;
        self.head = sha256_hex(note.as_bytes());
        self.to_ms = link.time_ms;
        Ok(link)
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
