//! One line of the log. The bytes that are hashed are the compact JSON of [`Entry`].

use crate::camera::Reading;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub v: u8,
    /// Position in the log.
    pub seq: u64,
    /// RFC 3339, UTC, taken from the service clock.
    pub time: String,
    pub actor: String,
    pub case: String,
    /// Absent for entries about the case itself.
    pub item: Option<String>,
    /// Position in the history of the item (or of the case).
    pub n: u64,
    /// Leaf hash, in hex, of the previous entry of the same history.
    pub prev: Option<String>,
    pub event: Event,
}

/// What a file is, as recorded when it entered the log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRecord {
    pub name: String,
    pub media_type: String,
    pub size: u64,
    pub chunk_size: u32,
    pub root: String,
}

/// What the service saw of the camera's signatures when a recording came in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capture {
    /// The verifier key of the camera.
    pub camera: String,
    /// SHA-256 of the newest link of the chain.
    pub head: String,
    pub seconds: u32,
    /// The camera closed the recording; false when it was cut off.
    pub closed: bool,
    /// What showed the service that the camera's key is held in a TPM. Absent for a key that
    /// is a file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tpm: Option<Box<TpmEvidence>>,
}

/// Everything in base64 is as the TPM wrote it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TpmEvidence {
    /// The certificate of the TPM's endorsement key, signed by its maker (DER).
    pub ek_certificate: String,
    /// Public areas of the attestation key and of the camera's key.
    pub attestation_key: String,
    pub camera_key: String,
    /// The attestation key's statement that the camera's key is in the same TPM, and its
    /// signature.
    pub certify: String,
    pub signature: String,
    /// Statements of witnesses that tried the chip when the camera was admitted.
    pub witnessed: Vec<String>,
    /// The last readings of both clocks the service had before this recording.
    pub before: Reading,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// A camera whose key is in a TPM was let in. Not part of any case.
    CameraEnrolled {
        camera: String,
        ek_certificate_sha256: String,
    },
    CaseOpened {
        kind: String,
        title: String,
    },
    AccessGranted {
        user: String,
        role: String,
    },
    AccessRevoked {
        user: String,
    },
    Received {
        file: FileRecord,
        /// Present when the file was signed second by second as a camera recorded it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        capture: Option<Capture>,
    },
    /// A new file made from another item, such as a blurred copy.
    Derived {
        file: FileRecord,
        source_item: String,
        source_root: String,
        regions_sha256: String,
    },
    RegionsSaved {
        sha256: String,
    },
    /// The copies made for the player, by their SHA-256.
    PreviewMade {
        preview_sha256: String,
        thumbnail_sha256: String,
    },
    Viewed {
        what: String,
    },
    Denied {
        what: String,
    },
    Exported {
        export_id: String,
        recipient: String,
    },
    RetentionSet {
        policy: String,
        until: Option<String>,
    },
    HoldSet {
        reason: String,
    },
    HoldReleased {
        reason: String,
    },
    Deleted {
        reason: String,
        root: String,
    },
}

impl Entry {
    /// The history an entry belongs to.
    pub fn subject(&self) -> String {
        match &self.item {
            Some(item) => item.clone(),
            None => format!("case:{}", self.case),
        }
    }

    pub fn encode(&self) -> String {
        serde_json::to_string(self).expect("an entry has only strings and integers")
    }

    /// Accepts only the exact encoding, so that no field can be hidden from one reader and shown to another.
    pub fn decode(data: &str) -> Option<Self> {
        let entry: Self = serde_json::from_str(data).ok()?;
        (entry.v == 1 && entry.encode() == data).then_some(entry)
    }
}
