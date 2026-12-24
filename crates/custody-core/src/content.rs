//! A file is hashed as a Merkle tree over fixed-size chunks, fed in pieces of any length.

use crate::merkle::{leaf_hash, Hash, Tree};
use sha2::{Digest, Sha256};

pub const CHUNK_SIZE: u32 = 1 << 20;
pub const MAX_CHUNK_SIZE: u32 = 64 << 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentDigest {
    pub size: u64,
    pub chunk_size: u32,
    pub root: Hash,
}

#[derive(Clone)]
pub struct ContentHasher {
    chunk_size: u32,
    tree: Tree,
    chunk: Sha256,
    filled: u32,
    size: u64,
}

impl ContentHasher {
    /// Returns `None` for a chunk size of zero or above [`MAX_CHUNK_SIZE`].
    pub fn new(chunk_size: u32) -> Option<Self> {
        (1..=MAX_CHUNK_SIZE).contains(&chunk_size).then(|| Self {
            chunk_size,
            tree: Tree::new(),
            chunk: fresh_chunk(),
            filled: 0,
            size: 0,
        })
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.size += data.len() as u64;
        while !data.is_empty() {
            let take = data.len().min((self.chunk_size - self.filled) as usize);
            self.chunk.update(&data[..take]);
            self.filled += take as u32;
            data = &data[take..];
            if self.filled == self.chunk_size {
                let done = std::mem::replace(&mut self.chunk, fresh_chunk());
                self.tree.push(done.finalize().into());
                self.filled = 0;
            }
        }
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn finish(mut self) -> ContentDigest {
        if self.filled > 0 {
            self.tree.push(self.chunk.finalize().into());
        }
        ContentDigest {
            size: self.size,
            chunk_size: self.chunk_size,
            root: self.tree.root(),
        }
    }
}

/// A chunk hash is the RFC 6962 leaf hash of the chunk, computed incrementally.
fn fresh_chunk() -> Sha256 {
    let mut h = Sha256::new();
    h.update([0x00]);
    h
}

pub fn digest(data: &[u8], chunk_size: u32) -> Option<ContentDigest> {
    let mut h = ContentHasher::new(chunk_size)?;
    h.update(data);
    Some(h.finish())
}

/// The same root computed without streaming, for tests and for readers of the format.
pub fn root_of_chunks(data: &[u8], chunk_size: usize) -> Hash {
    Tree::from_leaf_hashes(data.chunks(chunk_size).map(leaf_hash)).root()
}
