//! The two sinks of a sealed batch behind traits (plan DT3 D5): the ClickHouse inserts and the
//! S3 archive. Tests substitute fakes that fail on demand.

pub mod archive;
pub mod clickhouse;

use async_trait::async_trait;

use crate::batch::SealedBatch;
use wrapt_analytics_ingest::rows::IngestCounterRow;

/// A sink call failed. The text never carries row data or credentials.
#[derive(Debug, Clone, thiserror::Error)]
pub enum SinkError {
    /// The store could not be reached or answered with a server error; worth retrying.
    #[error("sink unavailable: {0}")]
    Unavailable(String),
}

/// The tables of a batch's ClickHouse inserts, in insert order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Table {
    /// `analytics.events`.
    Events,
    /// `analytics.consent_records`.
    ConsentRecords,
    /// `analytics.identify_pii_queue`.
    IdentifyPiiQueue,
    /// `analytics.forward_context`.
    ForwardContext,
}

impl Table {
    /// The table name.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Table::Events => "events",
            Table::ConsentRecords => "consent_records",
            Table::IdentifyPiiQueue => "identify_pii_queue",
            Table::ForwardContext => "forward_context",
        }
    }

    /// The part name in the deduplication token (`<batch_id>[:<part>]`): none for events.
    #[must_use]
    pub fn token_part(self) -> Option<&'static str> {
        match self {
            Table::Events => None,
            Table::ConsentRecords => Some("consent"),
            Table::IdentifyPiiQueue => Some("pii"),
            Table::ForwardContext => Some("forward"),
        }
    }
}

/// Inserts one table's rows of a sealed batch (one `INSERT`).
#[async_trait]
pub trait EventSink: Send + Sync {
    /// Inserts the batch's rows of `table`; a batch with none is not asked.
    ///
    /// # Errors
    /// The insert failed.
    async fn insert(&self, table: Table, batch: &SealedBatch) -> Result<(), SinkError>;
}

/// Inserts the edge's per-minute counter rows (`analytics.ingest_counters`, DT6b I4).
#[async_trait]
pub trait CounterSink: Send + Sync {
    /// Inserts `rows` in one `INSERT`; `id` identifies this exact set (a retry of a failed insert
    /// sends the same `id`, so a replicated table deduplicates it).
    ///
    /// # Errors
    /// The insert failed.
    async fn insert_counters(
        &self,
        id: uuid::Uuid,
        rows: &[IngestCounterRow],
    ) -> Result<(), SinkError>;
}

/// The two archive buckets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveBucket {
    /// Events, consent records and manifests (30 days).
    Events,
    /// Identify traits (7 days).
    Pii,
}

/// Writes archive objects.
#[async_trait]
pub trait ArchiveStore: Send + Sync {
    /// Puts one object.
    ///
    /// # Errors
    /// The put failed.
    async fn put(&self, bucket: ArchiveBucket, key: &str, body: Vec<u8>) -> Result<(), SinkError>;
}
