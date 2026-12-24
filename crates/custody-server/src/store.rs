//! A file is kept as its chunks, so that every chunk can be checked before it is sent.

use crate::error::{Error, Result};
use bytes::Bytes;
use custody_core::content::CHUNK_SIZE;
use custody_core::merkle::{leaf_hash, Hash, Tree};
use futures::stream::{self, Stream, StreamExt};
use object_store::{path::Path, ObjectStore, PutPayload};
use std::sync::Arc;

pub const CHUNK: u64 = CHUNK_SIZE as u64;

#[derive(Clone)]
pub struct Chunks(pub Arc<dyn ObjectStore>);

fn key(item: &str, index: u64) -> Path {
    Path::from(format!("items/{item}/{index:08}"))
}

impl Chunks {
    pub async fn put(&self, item: &str, index: u64, data: Bytes) -> Result<()> {
        self.0
            .put(&key(item, index), PutPayload::from(data))
            .await?;
        Ok(())
    }

    pub async fn get(&self, item: &str, index: u64) -> Result<Bytes> {
        match self.0.get(&key(item, index)).await {
            Ok(r) => Ok(r.bytes().await?),
            Err(object_store::Error::NotFound { .. }) => {
                Err(Error::Integrity(format!("chunk {index} of {item} is gone")))
            }
            Err(e) => Err(e.into()),
        }
    }

    pub async fn delete(&self, item: &str, count: u64) -> Result<()> {
        for index in 0..count {
            match self.0.delete(&key(item, index)).await {
                Ok(()) | Err(object_store::Error::NotFound { .. }) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    /// Bytes `from..to` of a file. `hashes` must already be checked against the root in the log.
    pub fn read(
        &self,
        item: String,
        hashes: Vec<Hash>,
        from: u64,
        to: u64,
    ) -> impl Stream<Item = Result<Bytes>> + Send + 'static {
        let store = self.clone();
        let (first, end) = (from / CHUNK, to.div_ceil(CHUNK));
        stream::iter(first..end).then(move |index| {
            let (store, item) = (store.clone(), item.clone());
            let expected = hashes.get(index as usize).copied();
            async move {
                let data = store.get(&item, index).await?;
                if Some(leaf_hash(&data)) != expected {
                    return Err(Error::Integrity(format!(
                        "chunk {index} of {item} was changed"
                    )));
                }
                let start = from.saturating_sub(index * CHUNK) as usize;
                let stop = (to - index * CHUNK).min(data.len() as u64) as usize;
                Ok(data.slice(start.min(stop)..stop))
            }
        })
    }
}

pub fn root_of(hashes: &[Hash]) -> Hash {
    Tree::from_leaf_hashes(hashes.iter().copied()).root()
}
