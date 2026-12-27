//! Recording-only object store seam. No operation can presign a final key through the service.
use async_trait::async_trait;
use std::time::Duration;

/// Object storage failed. Messages never contain object content or credentials.
#[derive(Debug, Clone, thiserror::Error)]
#[error("recording storage operation failed")]
pub struct StoreError;

/// Storage in the recordings bucket. Copies must use the source snapshot verified by `sha256`;
/// a changed source is an error, never an unchecked publication.
#[async_trait]
pub trait RecordingStore: Send + Sync {
    /// Presigns a staging PUT, with the supplied TTL.
    async fn presign_put(&self, key: &str, ttl: Duration) -> Result<String, StoreError>;
    /// Object length; `None` when absent.
    async fn head(&self, key: &str) -> Result<Option<u64>, StoreError>;
    /// SHA-256 of a stable object snapshot, remembered until `copy`.
    async fn sha256(&self, key: &str) -> Result<[u8; 32], StoreError>;
    /// Copies the verified source snapshot; refuses an existing destination.
    async fn copy(&self, from: &str, to: &str) -> Result<(), StoreError>;
    /// Deletes all versions; absence counts as success.
    async fn delete(&self, key: &str) -> Result<(), StoreError>;
    /// Lists keys under a prefix.
    async fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError>;
}
