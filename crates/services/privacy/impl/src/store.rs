//! The object-store seam (plan D1): exports, the tombstone ledger and the sealed replay records
//! live outside Postgres. The privacy service never depends on the files service; the
//! composition root implements [`PrivacyStore`] over its `ObjectStore`.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;

/// The three places the service keeps objects. Their lifecycles differ: exports expire after
/// 7 days, the ledger is kept, replay records expire after 40 days.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StoreBucket {
    /// `exports/<request>/<module>.json` and `exports/<request>/export.json`.
    Exports,
    /// `tombstones/<request>.json`: hashes only.
    Ledger,
    /// `replay/<request>.json`: sealed erasure selectors.
    Replay,
}

/// The object store failed. The text never contains object content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("object store: {0}")]
pub struct StoreError(pub String);

/// Where the service puts and reads objects.
#[async_trait]
pub trait PrivacyStore: Send + Sync {
    /// Writes (or overwrites) an object.
    async fn put(
        &self,
        bucket: StoreBucket,
        key: &str,
        bytes: Vec<u8>,
        content_type: &str,
    ) -> Result<(), StoreError>;

    /// Reads an object; `None` when it does not exist.
    async fn get(&self, bucket: StoreBucket, key: &str) -> Result<Option<Vec<u8>>, StoreError>;

    /// The keys that start with `prefix`, ascending.
    async fn list(&self, bucket: StoreBucket, prefix: &str) -> Result<Vec<String>, StoreError>;
}

/// Objects by bucket and key: the bytes and the content type.
type Objects = BTreeMap<(StoreBucket, String), (Vec<u8>, String)>;

/// An in-memory [`PrivacyStore`] for tests (this crate's and the app's). It can be told to fail
/// writes, to prove that a failed ledger write starts no erasure.
#[derive(Debug, Default)]
pub struct MemoryStore {
    objects: Mutex<Objects>,
    fail_puts: AtomicBool,
    fail_puts_ending_with: Mutex<Option<String>>,
}

impl MemoryStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// While `fail` is true every `put` fails with a [`StoreError`].
    pub fn set_fail_puts(&self, fail: bool) {
        self.fail_puts.store(fail, Ordering::SeqCst);
    }

    /// While set, every `put` whose key ends with `suffix` fails with a [`StoreError`]; `None`
    /// lifts it.
    pub fn set_fail_puts_ending_with(&self, suffix: Option<&str>) {
        *self
            .fail_puts_ending_with
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = suffix.map(str::to_owned);
    }

    /// The keys in `bucket`, ascending.
    #[must_use]
    pub fn keys(&self, bucket: StoreBucket) -> Vec<String> {
        self.lock()
            .keys()
            .filter(|(b, _)| *b == bucket)
            .map(|(_, k)| k.clone())
            .collect()
    }

    /// An object's bytes, when present.
    #[must_use]
    pub fn bytes(&self, bucket: StoreBucket, key: &str) -> Option<Vec<u8>> {
        self.lock()
            .get(&(bucket, key.to_owned()))
            .map(|(b, _)| b.clone())
    }

    /// An object's content type, when present.
    #[must_use]
    pub fn content_type(&self, bucket: StoreBucket, key: &str) -> Option<String> {
        self.lock()
            .get(&(bucket, key.to_owned()))
            .map(|(_, c)| c.clone())
    }

    /// Removes an object (a lifecycle expiry or a simulated loss).
    pub fn remove(&self, bucket: StoreBucket, key: &str) {
        self.lock().remove(&(bucket, key.to_owned()));
    }

    /// Removes every object of `bucket`.
    pub fn clear(&self, bucket: StoreBucket) {
        self.lock().retain(|(b, _), _| *b != bucket);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Objects> {
        self.objects
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[async_trait]
impl PrivacyStore for MemoryStore {
    async fn put(
        &self,
        bucket: StoreBucket,
        key: &str,
        bytes: Vec<u8>,
        content_type: &str,
    ) -> Result<(), StoreError> {
        if self
            .fail_puts_ending_with
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_deref()
            .is_some_and(|suffix| key.ends_with(suffix))
        {
            return Err(StoreError("the memory store is set to fail".to_owned()));
        }
        if self.fail_puts.load(Ordering::SeqCst) {
            return Err(StoreError("the memory store is set to fail".to_owned()));
        }
        self.lock()
            .insert((bucket, key.to_owned()), (bytes, content_type.to_owned()));
        Ok(())
    }

    async fn get(&self, bucket: StoreBucket, key: &str) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.bytes(bucket, key))
    }

    async fn list(&self, bucket: StoreBucket, prefix: &str) -> Result<Vec<String>, StoreError> {
        Ok(self
            .keys(bucket)
            .into_iter()
            .filter(|k| k.starts_with(prefix))
            .collect())
    }
}
