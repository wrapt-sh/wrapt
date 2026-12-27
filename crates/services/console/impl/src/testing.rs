//! In-memory recording storage, available only with feature `testing`.
use crate::{RecordingStore, StoreError};
use async_trait::async_trait;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::Mutex, time::Duration};

#[derive(Default)]
struct State {
    objects: BTreeMap<String, Vec<u8>>,
    verified: BTreeMap<String, Vec<u8>>,
    copies: usize,
    replacement: Option<Vec<u8>>,
}
/// In-memory store with stable verified snapshots and copy counts for race assertions.
#[derive(Default)]
pub struct MemoryStore(Mutex<State>);
impl MemoryStore {
    /// Simulates a copied object changing before it is acknowledged, for integrity tests.
    pub fn replace_next_copy(&self, bytes: Vec<u8>) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replacement = Some(bytes);
    }
    /// Simulates PUT to an issued staging URL (or seeds an existing final key in a test).
    pub fn put(&self, key: &str, bytes: Vec<u8>) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .objects
            .insert(key.into(), bytes);
    }
    /// Stored bytes, when present.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<Vec<u8>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .objects
            .get(key)
            .cloned()
    }
    /// Number of successful copies.
    #[must_use]
    pub fn copies(&self) -> usize {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .copies
    }
}
#[async_trait]
impl RecordingStore for MemoryStore {
    async fn presign_put(&self, key: &str, _: Duration) -> Result<String, StoreError> {
        Ok(format!("memory://recordings/{key}"))
    }
    async fn head(&self, key: &str) -> Result<Option<u64>, StoreError> {
        Ok(self.get(key).map(|v| v.len() as u64))
    }
    async fn sha256(&self, key: &str) -> Result<[u8; 32], StoreError> {
        let mut s = self.0.lock().map_err(|_| StoreError)?;
        let bytes = s.objects.get(key).ok_or(StoreError)?.clone();
        let hash = Sha256::digest(&bytes).into();
        if key.starts_with("incoming/recordings/") {
            s.verified.insert(key.into(), bytes);
        }
        Ok(hash)
    }
    async fn copy(&self, from: &str, to: &str) -> Result<(), StoreError> {
        let mut s = self.0.lock().map_err(|_| StoreError)?;
        if s.objects.contains_key(to) {
            return Err(StoreError);
        }
        let bytes = s.verified.remove(from).ok_or(StoreError)?;
        if s.objects.get(from) != Some(&bytes) {
            return Err(StoreError);
        }
        let bytes = s.replacement.take().unwrap_or(bytes);
        s.objects.insert(to.into(), bytes);
        s.copies += 1;
        Ok(())
    }
    async fn delete(&self, key: &str) -> Result<(), StoreError> {
        let mut s = self.0.lock().map_err(|_| StoreError)?;
        s.objects.remove(key);
        s.verified.remove(key);
        Ok(())
    }
    async fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        Ok(self
            .0
            .lock()
            .map_err(|_| StoreError)?
            .objects
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect())
    }
}
