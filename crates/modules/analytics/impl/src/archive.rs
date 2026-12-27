//! The reconciler's read side of the archive (plan DT3 D3, D14): the [`ArchiveReader`] trait the
//! composition root implements over the files service's object store, so this module never links
//! `wrapt-files` (the SV5 body-sink pattern), and the readers of manifests and batch objects.

use std::sync::Arc;

use async_trait::async_trait;
use jiff::Timestamp;
use wrapt_analytics_ingest::archive::{self, Record};
use wrapt_analytics_ingest::manifest::{ClosedMarker, Manifest};

/// Which bucket an object lives in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveBucket {
    /// `<prefix>-analytics-raw`: event objects and manifests (30 days).
    Events,
    /// `<prefix>-analytics-pii`: identify-trait objects (7 days).
    Pii,
}

/// Why an archive read failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ArchiveReadError {
    /// The object does not exist (expired, or never written).
    #[error("archive object not found")]
    NotFound,
    /// The store could not be reached or failed.
    #[error("archive store unavailable: {0}")]
    Unavailable(String),
}

/// Reads the archive: lists keys under a prefix and fetches whole objects.
#[async_trait]
pub trait ArchiveReader: Send + Sync {
    /// Every key under `prefix`, sorted.
    ///
    /// # Errors
    /// The store failed.
    async fn list(
        &self,
        bucket: ArchiveBucket,
        prefix: &str,
    ) -> Result<Vec<String>, ArchiveReadError>;

    /// The bytes of one object.
    ///
    /// # Errors
    /// [`ArchiveReadError::NotFound`] when it does not exist; otherwise the store failed.
    async fn get(&self, bucket: ArchiveBucket, key: &str) -> Result<Vec<u8>, ArchiveReadError>;

    /// Deletes one object with every version (the plugin purge, PL7). A missing object counts as
    /// deleted. The default refuses: a reader that cannot delete makes the purge fail and keep
    /// the object.
    ///
    /// # Errors
    /// The store failed, or this reader cannot delete.
    async fn delete(&self, bucket: ArchiveBucket, key: &str) -> Result<(), ArchiveReadError> {
        let _ = (bucket, key);
        Err(ArchiveReadError::Unavailable(
            "this archive reader cannot delete objects".to_owned(),
        ))
    }
}

/// A manifest or `closed` marker found under a manifest prefix.
#[derive(Debug, Clone)]
pub(crate) enum ManifestObject {
    /// A per-minute manifest.
    Manifest(Manifest),
    /// The marker a pod writes after its final manifest.
    Closed {
        pod: String,
        closed_at: Option<Timestamp>,
    },
}

/// The pod of an archive key (`…/pod=<pod>/…`).
pub(crate) fn pod_of_key(key: &str) -> Option<&str> {
    key.split('/').find_map(|part| part.strip_prefix("pod="))
}

/// The batch id of an object key (`…/<batch_id>.ndjson.zst`).
pub(crate) fn batch_of_key(key: &str) -> Option<uuid::Uuid> {
    let name = key.rsplit('/').next()?;
    uuid::Uuid::parse_str(name.strip_suffix(".ndjson.zst")?).ok()
}

/// Lists and parses every manifest and marker under `prefix`. An object that is gone between the
/// listing and the read is skipped; one that is not a manifest is an error of the run.
pub(crate) async fn read_manifests(
    reader: &Arc<dyn ArchiveReader>,
    prefix: &str,
) -> Result<Vec<ManifestObject>, ArchiveReadError> {
    let mut out = Vec::new();
    for key in reader.list(ArchiveBucket::Events, prefix).await? {
        let bytes = match reader.get(ArchiveBucket::Events, &key).await {
            Ok(bytes) => bytes,
            Err(ArchiveReadError::NotFound) => continue,
            Err(e) => return Err(e),
        };
        if key.ends_with("/closed") {
            let Some(pod) = pod_of_key(&key) else {
                continue;
            };
            let closed_at = serde_json::from_slice::<ClosedMarker>(&bytes)
                .ok()
                .map(|m| m.closed_at);
            out.push(ManifestObject::Closed {
                pod: pod.to_owned(),
                closed_at,
            });
        } else if key.ends_with(".json") {
            match Manifest::from_bytes(&bytes) {
                Ok(manifest) => out.push(ManifestObject::Manifest(manifest)),
                Err(e) => {
                    tracing::error!(%key, error = %e, "an archive manifest is unreadable");
                    return Err(ArchiveReadError::Unavailable(
                        "an archive manifest is unreadable".to_owned(),
                    ));
                }
            }
        }
    }
    Ok(out)
}

/// Fetches and decodes one batch object.
pub(crate) async fn read_records(
    reader: &Arc<dyn ArchiveReader>,
    bucket: ArchiveBucket,
    key: &str,
) -> Result<Vec<Record>, ArchiveReadError> {
    let bytes = reader.get(bucket, key).await?;
    archive::decode(&bytes).map_err(|e| {
        tracing::error!(%key, error = %e, "an archive object is unreadable");
        ArchiveReadError::Unavailable("an archive object is unreadable".to_owned())
    })
}
