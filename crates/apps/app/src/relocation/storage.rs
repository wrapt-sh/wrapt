//! The move's storage inventory (OV4f plan D4): every object-store namespace this
//! app's services own, registered by the service that owns it when it is built, **independent of
//! provisioning**. A deployment with `create_buckets = false` (pre-provisioned S3) is covered
//! the same as one that creates its own buckets, because the inventory is filled from the names
//! the services use, not from what `ensure_bucket` created.
//!
//! One inventory drives the export, the target's freshness check, every cleanup and the estimate.
//! `<prefix>-move`, the bucket that holds the bundle's parts, is never moved: it cannot be
//! registered and is never listed.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};

use wrapt_files::{ObjectStore, StoreError};
use wrapt_relocation_api::BucketEntry;

/// The suffix after `<bucket_prefix>-` of every namespace a service of this app owns. A new
/// bucket gets its suffix here and registers its name in the code that builds its service; the
/// tests fail when a bucket name in the code is missing from this list or from the inventory.
pub mod suffix {
    /// Attachments and images (files).
    pub const FILES: &str = "files";
    /// Media (files, the `media` purpose).
    pub const MEDIA: &str = "media";
    /// LLM request and response logs (ai).
    pub const LLM_LOGS: &str = "llm-logs";
    /// The privacy exports bucket.
    pub const PRIVACY_EXPORTS: &str = "privacy-exports";
    /// The privacy tombstone ledger.
    pub const PRIVACY_LEDGER: &str = "privacy-ledger";
    /// The privacy replay records.
    pub const PRIVACY_REPLAY: &str = "privacy-replay";
    /// Console session recordings.
    pub const RECORDINGS: &str = "recordings";
    /// Flag payloads (A/B tests).
    pub const FLAGS: &str = "flags";
    /// The analytics raw event archive.
    pub const ANALYTICS_RAW: &str = "analytics-raw";
    /// The analytics personal-data archive.
    pub const ANALYTICS_PII: &str = "analytics-pii";
    /// The revenue raw archive.
    pub const REVENUE_RAW: &str = "revenue-raw";
    /// The bundle's own bucket: never moved.
    pub const MOVE: &str = "move";

    /// Every namespace that moves.
    pub const MOVED: &[&str] = &[
        FILES,
        MEDIA,
        LLM_LOGS,
        PRIVACY_EXPORTS,
        PRIVACY_LEDGER,
        PRIVACY_REPLAY,
        RECORDINGS,
        #[cfg(feature = "bundled-plugins")]
        FLAGS,
        #[cfg(feature = "bundled-plugins")]
        ANALYTICS_RAW,
        #[cfg(feature = "bundled-plugins")]
        ANALYTICS_PII,
        #[cfg(feature = "bundled-plugins")]
        REVENUE_RAW,
    ];
}

/// `<prefix>-<suffix>`.
#[must_use]
pub fn bucket_name(prefix: &str, suffix: &str) -> String {
    format!("{prefix}-{suffix}")
}

/// The bucket of the bundle's parts (`<prefix>-move`).
#[must_use]
pub fn move_bucket(prefix: &str) -> String {
    bucket_name(prefix, suffix::MOVE)
}

/// The buckets the services of this app own. Cheap to clone; clones share the set.
#[derive(Clone, Default)]
pub struct StorageInventory {
    names: Arc<Mutex<BTreeSet<String>>>,
}

impl std::fmt::Debug for StorageInventory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StorageInventory")
            .field("buckets", &self.buckets().len())
            .finish()
    }
}

impl StorageInventory {
    /// Registers `bucket`. Idempotent. The bundle's own bucket (`...-move`) is ignored.
    pub fn register(&self, bucket: &str) {
        if bucket.ends_with("-move") {
            return;
        }
        self.names
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(bucket.to_owned());
    }

    /// Every registered bucket, sorted.
    #[must_use]
    pub fn buckets(&self) -> Vec<String> {
        self.names
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .cloned()
            .collect()
    }

    /// What every registered bucket holds now: object count and bytes, sorted by name. A bucket
    /// that does not exist yet counts as empty.
    ///
    /// # Errors
    /// The store failed.
    pub async fn usage(&self, store: &dyn ObjectStore) -> Result<Vec<BucketEntry>, StoreError> {
        let mut out = Vec::new();
        for name in self.buckets() {
            let objects = match store.list_objects(&name, "").await {
                Ok(objects) => objects,
                Err(StoreError::NotFound) => Vec::new(),
                Err(error) => return Err(error),
            };
            out.push(BucketEntry {
                name,
                objects: objects.len() as u64,
                bytes: objects.iter().map(|o| o.size).sum(),
            });
        }
        Ok(out)
    }
}
