//! One line of the log. The bytes that are hashed are the compact JSON of [`Entry`].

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
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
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
