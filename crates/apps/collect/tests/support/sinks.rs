//! Fake sinks that fail on demand and record what they were given.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_collect::batch::SealedBatch;
use wrapt_collect::sinks::{ArchiveBucket, ArchiveStore, EventSink, SinkError, Table};

/// One successful insert.
#[derive(Debug, Clone)]
pub struct Inserted {
    pub table: Table,
    pub batch_id: Uuid,
    /// The `batch_id` of every row the insert carried.
    pub row_batch_ids: Vec<Uuid>,
    pub rows: usize,
}

#[derive(Default)]
pub struct FakeSink {
    pub down: AtomicBool,
    pub fail_tables: Mutex<HashSet<Table>>,
    pub attempts: AtomicUsize,
    pub inserted: Mutex<Vec<Inserted>>,
}

impl FakeSink {
    pub fn set_down(&self, down: bool) {
        self.down.store(down, Ordering::SeqCst);
    }

    pub fn fail_table(&self, table: Table, fail: bool) {
        let mut set = self.fail_tables.lock().unwrap();
        if fail {
            set.insert(table);
        } else {
            set.remove(&table);
        }
    }

    pub fn attempts(&self) -> usize {
        self.attempts.load(Ordering::SeqCst)
    }

    pub fn inserted(&self) -> Vec<Inserted> {
        self.inserted.lock().unwrap().clone()
    }

    pub fn inserted_into(&self, table: Table) -> Vec<Inserted> {
        self.inserted()
            .into_iter()
            .filter(|i| i.table == table)
            .collect()
    }
}

#[async_trait]
impl EventSink for FakeSink {
    async fn insert(&self, table: Table, batch: &SealedBatch) -> Result<(), SinkError> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        if self.down.load(Ordering::SeqCst) || self.fail_tables.lock().unwrap().contains(&table) {
            return Err(SinkError::Unavailable("fake ClickHouse is down".to_owned()));
        }
        let (row_batch_ids, rows) = match table {
            Table::Events => (
                batch
                    .rows
                    .events
                    .iter()
                    .map(|r| r.batch_id)
                    .collect::<Vec<_>>(),
                batch.rows.events.len(),
            ),
            Table::ConsentRecords => (
                batch
                    .rows
                    .consent_records
                    .iter()
                    .map(|r| r.batch_id)
                    .collect(),
                batch.rows.consent_records.len(),
            ),
            Table::IdentifyPiiQueue => (
                batch
                    .rows
                    .identify_rows
                    .iter()
                    .map(|r| r.batch_id)
                    .collect(),
                batch.rows.identify_rows.len(),
            ),
            Table::ForwardContext => (Vec::new(), batch.rows.forward_rows.len()),
        };
        self.inserted.lock().unwrap().push(Inserted {
            table,
            batch_id: batch.id,
            row_batch_ids,
            rows,
        });
        Ok(())
    }
}

/// One successful put.
#[derive(Debug, Clone)]
pub struct Put {
    pub bucket: ArchiveBucket,
    pub key: String,
    pub body: Vec<u8>,
}

#[derive(Default)]
pub struct FakeStore {
    pub down: AtomicBool,
    /// Fail only `manifests/` keys.
    pub fail_manifests: AtomicBool,
    /// Fail only objects that are not under `manifests/`.
    pub fail_objects: AtomicBool,
    /// The next this-many manifest puts are stored and then report an error (a lost response).
    pub persist_then_fail_manifests: AtomicUsize,
    /// The next this-many non-manifest puts wait this long (virtual time) before they store.
    pub slow_objects_ms: AtomicUsize,
    pub attempts: AtomicUsize,
    pub puts: Mutex<Vec<Put>>,
}

impl FakeStore {
    pub fn persist_then_fail_manifests(&self, n: usize) {
        self.persist_then_fail_manifests.store(n, Ordering::SeqCst);
    }

    /// Object puts (not manifests) take this long before they are stored.
    pub fn slow_objects(&self, ms: usize) {
        self.slow_objects_ms.store(ms, Ordering::SeqCst);
    }

    pub fn set_down(&self, down: bool) {
        self.down.store(down, Ordering::SeqCst);
    }

    pub fn fail_manifests(&self, fail: bool) {
        self.fail_manifests.store(fail, Ordering::SeqCst);
    }

    pub fn fail_objects(&self, fail: bool) {
        self.fail_objects.store(fail, Ordering::SeqCst);
    }

    pub fn attempts(&self) -> usize {
        self.attempts.load(Ordering::SeqCst)
    }

    pub fn puts(&self) -> Vec<Put> {
        self.puts.lock().unwrap().clone()
    }

    /// Successful puts whose key starts with `prefix`, in write order.
    pub fn puts_under(&self, prefix: &str) -> Vec<Put> {
        self.puts()
            .into_iter()
            .filter(|p| p.key.starts_with(prefix))
            .collect()
    }

    /// The manifests written so far, decoded, in write order.
    pub fn manifests(&self) -> Vec<wrapt_analytics_ingest::manifest::Manifest> {
        self.puts_under("manifests/")
            .iter()
            .filter(|p| p.key.ends_with(".json"))
            .map(|p| wrapt_analytics_ingest::manifest::Manifest::from_bytes(&p.body).unwrap())
            .collect()
    }
}

#[async_trait]
impl ArchiveStore for FakeStore {
    async fn put(&self, bucket: ArchiveBucket, key: &str, body: Vec<u8>) -> Result<(), SinkError> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        let is_manifest = key.starts_with("manifests/");
        if self.down.load(Ordering::SeqCst)
            || (is_manifest && self.fail_manifests.load(Ordering::SeqCst))
            || (!is_manifest && self.fail_objects.load(Ordering::SeqCst))
        {
            return Err(SinkError::Unavailable("fake S3 is down".to_owned()));
        }
        let slow = self.slow_objects_ms.load(Ordering::SeqCst);
        if !is_manifest && slow > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(slow as u64)).await;
        }
        self.puts.lock().unwrap().push(Put {
            bucket,
            key: key.to_owned(),
            body,
        });
        let lost = self.persist_then_fail_manifests.load(Ordering::SeqCst);
        if is_manifest && lost > 0 {
            self.persist_then_fail_manifests
                .store(lost - 1, Ordering::SeqCst);
            return Err(SinkError::Unavailable("response lost".to_owned()));
        }
        Ok(())
    }
}
