//! The archive writer: batch objects, the registration manifest, the per-minute manifests and
//! the `closed` marker (plan DT3 D4).
//!
//! A pod writes manifest `seq = 0` (empty) and must see it succeed before its first archive
//! `PUT`, so every pod that ever archived a batch is discoverable by the reconciler. Then it
//! writes one manifest per minute, also when no batch was archived in it, listing the batches
//! whose archive write completed since the previous one.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use jiff::Timestamp;
use wrapt_analytics_ingest::archive::{self, Record, Stream};
use wrapt_analytics_ingest::manifest::{ClosedMarker, Manifest, ManifestBatch};

use crate::batch::SealedBatch;
use crate::clock::{Clock, floor_minute};
use crate::sinks::{ArchiveBucket, ArchiveStore, SinkError};

/// Which objects of a batch are already written (a retry writes only the rest).
#[derive(Debug, Default, Clone, Copy)]
pub struct ArchiveProgress {
    /// The PII object (traits) is written.
    pub pii_done: bool,
    /// The event object is written.
    pub events_done: bool,
}

#[derive(Debug, Default)]
struct ManifestState {
    registered: bool,
    next_seq: u64,
    closed: bool,
    /// The manifest that was attempted and not yet acknowledged: its key and body are frozen,
    /// so a retry writes the same object (a lost response may have stored it already).
    frozen: Option<FrozenManifest>,
}

#[derive(Debug)]
struct FrozenManifest {
    key: String,
    body: Vec<u8>,
}

/// Writes the archive of one pod incarnation.
pub struct Archiver {
    store: Arc<dyn ArchiveStore>,
    pod: String,
    clock: Clock,
    timeout: Duration,
    state: tokio::sync::Mutex<ManifestState>,
    completed: Mutex<Vec<ManifestBatch>>,
}

impl std::fmt::Debug for Archiver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Archiver")
            .field("pod", &self.pod)
            .finish_non_exhaustive()
    }
}

impl Archiver {
    /// An archiver for the pod incarnation `pod` ([`archive::new_pod_id`]).
    #[must_use]
    pub fn new(store: Arc<dyn ArchiveStore>, pod: String, clock: Clock, timeout: Duration) -> Self {
        Self {
            store,
            pod,
            clock,
            timeout,
            state: tokio::sync::Mutex::new(ManifestState::default()),
            completed: Mutex::new(Vec::new()),
        }
    }

    /// The pod incarnation id.
    #[must_use]
    pub fn pod(&self) -> &str {
        &self.pod
    }

    async fn put(&self, bucket: ArchiveBucket, key: &str, body: Vec<u8>) -> Result<(), SinkError> {
        match tokio::time::timeout(self.timeout, self.store.put(bucket, key, body)).await {
            Ok(result) => result,
            Err(_) => Err(SinkError::Unavailable("timeout".to_owned())),
        }
    }

    /// Writes the registration manifest (`seq = 0`) unless it is already written. Every archive
    /// `PUT` goes through this first: while it fails no object is written.
    ///
    /// # Errors
    /// The manifest could not be written.
    pub async fn ensure_registered(&self) -> Result<(), SinkError> {
        let mut state = self.state.lock().await;
        self.register_locked(&mut state).await
    }

    async fn register_locked(&self, state: &mut ManifestState) -> Result<(), SinkError> {
        if state.registered {
            return Ok(());
        }
        let minute = floor_minute(self.clock.now());
        let manifest = Manifest {
            pod: self.pod.clone(),
            seq: 0,
            minute,
            batches: Vec::new(),
            pending_since: BTreeMap::new(),
        };
        let body = manifest
            .to_bytes()
            .map_err(|_| SinkError::Unavailable("manifest cannot be encoded".to_owned()))?;
        self.put(
            ArchiveBucket::Events,
            &archive::manifest_key(minute, &self.pod, 0),
            body,
        )
        .await?;
        state.registered = true;
        state.next_seq = 1;
        Ok(())
    }

    /// Writes the batch's objects, the PII object first, skipping what `progress` says is done.
    /// When both are written the batch is queued for the next manifest.
    ///
    /// # Errors
    /// The registration manifest or an object could not be written.
    pub async fn archive(
        &self,
        batch: &SealedBatch,
        progress: &mut ArchiveProgress,
    ) -> Result<(), SinkError> {
        self.ensure_registered().await?;
        let events_key = archive::object_key(Stream::Events, batch.sealed_at, &self.pod, batch.id);
        let pii_key = (!batch.rows.identify_rows.is_empty())
            .then(|| archive::object_key(Stream::Pii, batch.sealed_at, &self.pod, batch.id));
        if let (Some(key), false) = (&pii_key, progress.pii_done) {
            let records: Vec<Record> = batch
                .rows
                .identify_rows
                .iter()
                .cloned()
                .map(Record::Pii)
                .collect();
            let body = archive::encode(&records)
                .map_err(|_| SinkError::Unavailable("archive cannot be encoded".to_owned()))?;
            self.put(ArchiveBucket::Pii, key, body).await?;
            progress.pii_done = true;
        }
        if !progress.events_done {
            let records: Vec<Record> = batch
                .rows
                .events
                .iter()
                .map(|e| Record::Event(Box::new(e.clone())))
                .chain(
                    batch
                        .rows
                        .consent_records
                        .iter()
                        .cloned()
                        .map(Record::Consent),
                )
                .collect();
            let body = archive::encode(&records)
                .map_err(|_| SinkError::Unavailable("archive cannot be encoded".to_owned()))?;
            self.put(ArchiveBucket::Events, &events_key, body).await?;
            progress.events_done = true;
        }
        let entry = manifest_entry(batch, events_key, pii_key);
        self.completed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(entry);
        Ok(())
    }

    /// Writes the manifest of `minute` (the minute that just ended) with the batches archived
    /// since the previous one. On a failure the batches stay listed for the next attempt and
    /// `seq` does not advance.
    ///
    /// # Errors
    /// The registration or the manifest could not be written.
    pub async fn write_manifest(
        &self,
        minute: Timestamp,
        pending_since: BTreeMap<u16, Timestamp>,
    ) -> Result<(), SinkError> {
        let mut state = self.state.lock().await;
        self.register_locked(&mut state).await?;
        if state.closed {
            return Ok(());
        }
        self.manifest_locked(&mut state, minute, pending_since)
            .await
    }

    /// Writes one manifest. A manifest that was attempted before is written again with exactly
    /// the same key and body, and nothing else is written in this call: the batches archived
    /// since go into the next sequence number, written only after this one succeeded.
    async fn manifest_locked(
        &self,
        state: &mut ManifestState,
        minute: Timestamp,
        pending_since: BTreeMap<u16, Timestamp>,
    ) -> Result<(), SinkError> {
        if state.frozen.is_none() {
            let batches = std::mem::take(
                &mut *self
                    .completed
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner),
            );
            let manifest = Manifest {
                pod: self.pod.clone(),
                seq: state.next_seq,
                minute,
                batches,
                pending_since,
            };
            let body = manifest
                .to_bytes()
                .map_err(|_| SinkError::Unavailable("manifest cannot be encoded".to_owned()))?;
            state.frozen = Some(FrozenManifest {
                key: archive::manifest_key(minute, &self.pod, manifest.seq),
                body,
            });
        }
        let Some(frozen) = &state.frozen else {
            return Ok(());
        };
        self.put(ArchiveBucket::Events, &frozen.key, frozen.body.clone())
            .await?;
        state.frozen = None;
        state.next_seq += 1;
        Ok(())
    }

    /// Graceful shutdown: a final manifest, then the `closed` marker. When `quiesced` is false
    /// (deliveries were still running at the end of the grace period) the marker is not written:
    /// an object that completes later is not in any manifest, and the reconciler must repair
    /// the pod from a listing.
    ///
    /// # Errors
    /// The registration, the manifest or the marker could not be written; a pod without a
    /// marker is repaired by the reconciler.
    pub async fn close(
        &self,
        pending_since: BTreeMap<u16, Timestamp>,
        quiesced: bool,
    ) -> Result<(), SinkError> {
        let mut state = self.state.lock().await;
        self.register_locked(&mut state).await?;
        let now = self.clock.now();
        // A manifest left over from a failed attempt goes first (same key and body); the final
        // one then lists everything archived since.
        if state.frozen.is_some() {
            self.manifest_locked(&mut state, floor_minute(now), pending_since.clone())
                .await?;
        }
        self.manifest_locked(&mut state, floor_minute(now), pending_since)
            .await?;
        if !quiesced {
            return Ok(());
        }
        let marker = ClosedMarker {
            pod: self.pod.clone(),
            last_seq: state.next_seq - 1,
            closed_at: now,
        };
        let body = serde_json::to_vec(&marker)
            .map_err(|_| SinkError::Unavailable("marker cannot be encoded".to_owned()))?;
        self.put(
            ArchiveBucket::Events,
            &archive::closed_key(now, &self.pod),
            body,
        )
        .await?;
        state.closed = true;
        Ok(())
    }
}

fn manifest_entry(batch: &SealedBatch, key: String, pii_key: Option<String>) -> ManifestBatch {
    let mut rows_by_property: BTreeMap<u16, u64> = BTreeMap::new();
    for event in &batch.rows.events {
        *rows_by_property.entry(event.property_id).or_default() += 1;
    }
    let times = batch
        .rows
        .events
        .iter()
        .map(|e| e.received_at)
        .chain(batch.rows.consent_records.iter().map(|c| c.timestamp))
        .chain(batch.rows.identify_rows.iter().map(|p| p.received_at));
    let (mut min, mut max) = (i64::MAX, i64::MIN);
    for t in times {
        min = min.min(t);
        max = max.max(t);
    }
    let to_ts = |ms: i64| Timestamp::from_millisecond(ms).unwrap_or(batch.sealed_at);
    let (min_received_at, max_received_at) = if min > max {
        (batch.sealed_at, batch.sealed_at)
    } else {
        (to_ts(min), to_ts(max))
    };
    ManifestBatch {
        batch_id: batch.id,
        key,
        pii_key,
        rows: batch.rows.events.len() as u64,
        rows_by_property,
        consent_rows: batch.rows.consent_records.len() as u64,
        pii_rows: batch.rows.identify_rows.len() as u64,
        min_received_at,
        max_received_at,
    }
}
