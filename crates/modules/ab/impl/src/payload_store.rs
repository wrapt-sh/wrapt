//! Where compiled payloads are published (plan D11, ADR-0071 section 5): a module port the
//! composition root implements over the object store, plus an in-memory store for tests and an
//! unavailable one for processes without object storage.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use bytes::Bytes;
use wrapt_ab_api::AbError;

/// The cache header of the immutable `flags/v1/{client_key}/{version}.json` objects.
pub const IMMUTABLE_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";
/// The cache header of the mutable `flags/v1/{client_key}.json` object.
pub const LATEST_CACHE_CONTROL: &str =
    "public, max-age=30, stale-while-revalidate=300, stale-if-error=86400";

/// Writes published payload objects. Keys are relative to the store's bucket, for example
/// `flags/v1/sdk-0123456789abcdef.json`.
#[async_trait]
pub trait PayloadStore: Send + Sync {
    /// Writes `body` at `key` as `application/json` with the given `Cache-Control`.
    ///
    /// # Errors
    /// `Unavailable` when the store cannot be reached or is not configured.
    async fn put(&self, key: &str, body: Bytes, cache_control: &str) -> Result<(), AbError>;
}

struct Unavailable;

#[async_trait]
impl PayloadStore for Unavailable {
    async fn put(&self, _: &str, _: Bytes, _: &str) -> Result<(), AbError> {
        Err(AbError::Unavailable)
    }
}

impl dyn PayloadStore {
    /// A store that refuses every write: publication jobs retry until a real one is wired.
    #[must_use]
    pub fn unavailable() -> Arc<dyn PayloadStore> {
        Arc::new(Unavailable)
    }
}

/// One published object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredPayload {
    /// The bytes written.
    pub body: Bytes,
    /// The `Cache-Control` written with them.
    pub cache_control: String,
}

/// An in-memory store that records every object (tests).
#[derive(Default)]
pub struct MemoryPayloadStore {
    objects: Mutex<BTreeMap<String, StoredPayload>>,
    writes: Mutex<Vec<String>>,
}

impl MemoryPayloadStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The current object at `key`.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<StoredPayload> {
        self.objects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .cloned()
    }

    /// Every key written, in write order (a key written twice appears twice).
    #[must_use]
    pub fn writes(&self) -> Vec<String> {
        self.writes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl PayloadStore for MemoryPayloadStore {
    async fn put(&self, key: &str, body: Bytes, cache_control: &str) -> Result<(), AbError> {
        self.objects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                key.to_owned(),
                StoredPayload {
                    body,
                    cache_control: cache_control.to_owned(),
                },
            );
        self.writes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(key.to_owned());
        Ok(())
    }
}

impl std::fmt::Debug for MemoryPayloadStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryPayloadStore").finish_non_exhaustive()
    }
}
