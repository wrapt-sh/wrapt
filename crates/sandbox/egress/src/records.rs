//! The access log and the records queue (AG3 plan D12, ADR-0055 section 4, ADR-0057 control 11).
//!
//! Every connection or request, allowed or denied, is logged as one `egress.access` event (never
//! headers, credentials or paths) and queued as an [`EgressRecord`] for the core's records route.
//! The queue is bounded; when it is full the oldest record is dropped and counted, and the count
//! is logged as an `egress.audit_dropped` warning, so loss is visible, never silent.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_egress_api::internal::{EgressRecord, MAX_RECORDS_PER_BATCH, RecordBatch};

use crate::core_client::{CoreClient, PostError};

/// Reason recorded when a tunnel or exchange was cut because its permission was withdrawn.
pub const POLICY_WITHDRAWN: &str = "policy_withdrawn";

/// A bounded queue of records waiting for the core.
#[derive(Debug)]
pub struct RecordQueue {
    capacity: usize,
    inner: Mutex<VecDeque<EgressRecord>>,
    dropped: AtomicU64,
}

impl RecordQueue {
    /// An empty queue holding at most `capacity` records.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            inner: Mutex::new(VecDeque::new()),
            dropped: AtomicU64::new(0),
        }
    }

    /// Adds a record; when the queue is full the oldest is dropped and counted.
    pub fn push(&self, record: EgressRecord) {
        let mut q = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while q.len() >= self.capacity {
            q.pop_front();
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        q.push_back(record);
    }

    /// Takes up to `max` records from the front.
    pub fn take(&self, max: usize) -> Vec<EgressRecord> {
        let mut q = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let n = max.min(q.len());
        q.drain(..n).collect()
    }

    /// How many records wait.
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Whether nothing waits.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Counts records lost for another reason (a batch the core refused for good).
    pub fn count_dropped(&self, n: u64) {
        self.dropped.fetch_add(n, Ordering::Relaxed);
    }

    /// The number dropped since the last call; logs the `egress.audit_dropped` warning when not zero.
    pub fn report_dropped(&self) -> u64 {
        let n = self.dropped.swap(0, Ordering::Relaxed);
        if n > 0 {
            tracing::warn!(
                target: "egress.audit_dropped",
                dropped = n,
                "egress.audit_dropped: {n} egress records were dropped before reaching the core"
            );
        }
        n
    }
}

/// What the access log needs besides the record itself.
#[derive(Debug, Clone, Copy, Default)]
pub struct AccessExtras {
    /// The upstream address that was dialled.
    pub upstream: Option<SocketAddr>,
}

/// Logs and queues records.
#[derive(Debug)]
pub struct Recorder {
    queue: std::sync::Arc<RecordQueue>,
}

impl Recorder {
    /// A recorder feeding `queue`.
    #[must_use]
    pub fn new(queue: std::sync::Arc<RecordQueue>) -> Self {
        Self { queue }
    }

    /// Logs the access event and queues the record.
    pub fn record(&self, record: EgressRecord, extras: AccessExtras) {
        tracing::info!(
            target: "egress.access",
            sandbox = %record.sandbox,
            subject = %record.subject,
            channel = record.channel.as_str(),
            host = %record.host,
            port = record.port,
            decision = match record.decision {
                wrapt_egress_api::internal::Verdict::Allow => "allow",
                wrapt_egress_api::internal::Verdict::Deny => "deny",
            },
            reason = record.reason.as_deref().unwrap_or(""),
            upstream = extras.upstream.map(|a| a.to_string()).unwrap_or_default(),
            bytes_up = record.bytes_up,
            bytes_down = record.bytes_down,
            duration_ms = record.duration_ms,
            "egress access"
        );
        self.queue.push(record);
    }

    /// Logs a refusal that has no sandbox to attribute it to (unknown source address, directory
    /// not loaded yet); nothing is queued because the core has nobody to attribute it to.
    pub fn log_unattributed(&self, channel: &str, host: &str, port: u16, reason: &str) {
        tracing::info!(
            target: "egress.access",
            sandbox = "",
            subject = "",
            channel,
            host,
            port,
            decision = "deny",
            reason,
            "egress access"
        );
    }
}

/// Posts queued records to the core in batches of at most 500, with one fixed `Idempotency-Key`
/// per batch kept across retries, so a retried batch is replayed by the core, not applied twice.
#[derive(Debug)]
pub struct Flusher {
    queue: std::sync::Arc<RecordQueue>,
    client: CoreClient,
    pending: Option<(Uuid, Vec<EgressRecord>)>,
}

impl Flusher {
    /// A flusher for `queue`.
    #[must_use]
    pub fn new(queue: std::sync::Arc<RecordQueue>, client: CoreClient) -> Self {
        Self {
            queue,
            client,
            pending: None,
        }
    }

    /// Posts batches until the queue is empty or the core refuses. Returns whether everything
    /// queued so far was delivered (`false` means retry later, with the same batch and key).
    pub async fn flush_once(&mut self) -> bool {
        self.queue.report_dropped();
        loop {
            if self.pending.is_none() {
                let records = self.queue.take(MAX_RECORDS_PER_BATCH);
                if records.is_empty() {
                    return true;
                }
                self.pending = Some((Uuid::now_v7(), records));
            }
            let Some((key, records)) = self.pending.take() else {
                return true;
            };
            let batch = RecordBatch { records };
            match self.client.post_records(key, &batch).await {
                Ok(()) => {}
                Err(PostError::Rejected(status)) => {
                    // The core will never accept this batch (a malformed one, say); keeping it
                    // would block everything behind it. The loss is counted and logged.
                    tracing::warn!(status, "the core rejected a records batch for good");
                    self.queue.count_dropped(batch.records.len() as u64);
                    self.queue.report_dropped();
                }
                Err(PostError::Retry) => {
                    self.pending = Some((key, batch.records));
                    return false;
                }
            }
        }
    }

    /// The flush loop: every `interval`, with backoff (doubling up to 16 intervals) while the core
    /// fails, until `stop` fires, then one last attempt.
    pub async fn run(mut self, interval: Duration, stop: CancellationToken) {
        let mut delay = interval;
        loop {
            tokio::select! {
                () = stop.cancelled() => break,
                () = tokio::time::sleep(delay) => {}
            }
            delay = if self.flush_once().await {
                interval
            } else {
                (delay * 2).min(interval * 16)
            };
        }
        let _ = tokio::time::timeout(Duration::from_secs(2), self.flush_once()).await;
    }
}
