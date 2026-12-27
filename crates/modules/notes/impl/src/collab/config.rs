//! Collaboration settings with the values of plan D6 and D7 as defaults, and the seams tests use.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_db::Tx;
use wrapt_notes_api::NotesError;

/// Where a transaction is about to commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitSite {
    /// A document flush.
    Flush,
    /// A compaction.
    Compaction,
    /// A server operation (plan D10).
    Operation,
}

/// What a test makes `COMMIT` do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CommitFault {
    /// Nothing.
    #[default]
    None,
    /// The transaction rolls back and the flush reports a failure that certainly did not commit.
    FailBeforeCommit,
    /// The transaction commits, but the commit reports a failure: the outcome is uncertain to the
    /// caller (a lost connection during `COMMIT`).
    FailAfterCommit,
}

/// Fault injection and pauses for tests (plan E3). Production leaves it `None`.
#[async_trait::async_trait]
pub trait CollabHooks: Send + Sync {
    /// Runs inside the write transaction, after the rows are inserted and before `COMMIT`; a
    /// test blocks here to hold a transaction open.
    async fn before_commit(&self, _site: CommitSite, _note: Uuid) {}

    /// What `COMMIT` does for this transaction.
    fn commit_fault(&self, _site: CommitSite, _note: Uuid) -> CommitFault {
        CommitFault::None
    }

    /// Runs in a compaction right after it took its locks.
    async fn after_compact_lock(&self, _note: Uuid) {}

    /// Runs in the actor before a queued server operation locks its request row (E7): a test
    /// holds the operation here while the caller abandons the request.
    async fn before_request_lock(&self, _note: Uuid) {}

    /// Whether the `notes_access` notifications are swallowed, so that only the periodic check
    /// repairs a stale session (E5 "missed notifications").
    fn suppress_access_notices(&self) -> bool {
        false
    }

    /// Whether a socket of `user` stops writing its queued messages (E5): a test uses it to
    /// hold messages in the queue while access changes.
    fn hold_outbound(&self, _user: Uuid) -> bool {
        false
    }

    /// Runs in a socket's join after its access verdict and before the document is loaded: a
    /// test stalls the join here while access changes.
    async fn before_join(&self, _note: Uuid, _user: Uuid) {}
}

/// What a flush tells the projection trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlushEvent {
    /// The note.
    pub note_id: Uuid,
    /// The highest `doc_update.seq` the flush wrote.
    pub doc_seq: i64,
    /// Whether people changed the document (as opposed to a server operation).
    pub human: bool,
}

/// The hook Group F fills: it enqueues `notes.project` (unique per note, delay 2 s) in the flush
/// transaction.
pub trait ProjectionTrigger: Send + Sync {
    /// Called inside the fenced flush transaction, before `COMMIT`.
    fn after_flush<'a>(
        &'a self,
        tx: &'a mut Tx,
        event: &'a FlushEvent,
    ) -> BoxFuture<'a, Result<(), NotesError>>;
}

/// The trigger until Group F: does nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoProjection;

impl ProjectionTrigger for NoProjection {
    fn after_flush<'a>(
        &'a self,
        _tx: &'a mut Tx,
        _event: &'a FlushEvent,
    ) -> BoxFuture<'a, Result<(), NotesError>> {
        Box::pin(async { Ok(()) })
    }
}

/// The collaboration runtime's settings. [`Default`] is the production configuration.
#[derive(Clone)]
pub struct CollabConfig {
    /// How often a standby tries the lock (D6: 2 s).
    pub poll_interval: Duration,
    /// How often the leader runs `SELECT 1` on its lock connection (D6: 2 s).
    pub heartbeat_interval: Duration,
    /// How long one heartbeat may take before it counts as an error.
    pub heartbeat_timeout: Duration,
    /// The flush interval (D7: 250 ms).
    pub flush_interval: Duration,
    /// The largest merged row of a flush (D7: 2 MB).
    pub flush_row_bytes: usize,
    /// The first retry delay after a failed flush (D7: 250 ms).
    pub retry_initial: Duration,
    /// The longest retry delay (D7: 5 s).
    pub retry_max: Duration,
    /// After this long of failures the document's sockets close with 1013 (D7: 30 s).
    pub fail_close_after: Duration,
    /// The largest client Update frame (D7: 2 MB).
    pub max_update_bytes: usize,
    /// The largest first SyncStep2 after a join (D7: 20 MB).
    pub max_first_sync_bytes: usize,
    /// The document size that raises a warning (D7: 5 MB).
    pub soft_doc_bytes: usize,
    /// The document size over which it is read-only (D7: 20 MB).
    pub hard_doc_bytes: usize,
    /// An actor with no session and nothing pending unloads after this long (D7: 60 s).
    pub idle_unload: Duration,
    /// The memory budget for open documents, at three times their encoded size (D7: 2 GB).
    pub memory_budget: usize,
    /// How long a load waits for the document's write barrier (D7: 30 s).
    pub load_lock_timeout: Duration,
    /// How long a graceful shutdown waits for the flush of every actor.
    pub graceful_flush_timeout: Duration,
    /// The `Retry-After` of a standby's `503`, in seconds.
    pub retry_after_secs: u64,
    /// The mailbox size of a document actor.
    pub mailbox: usize,
    /// The server's WebSocket ping interval (D8: 30 s).
    pub ping_interval: Duration,
    /// A socket that sent nothing (not even a pong) for this long closes with 1001 (D8: 45 s).
    pub idle_timeout: Duration,
    /// Sync messages per second and socket; over it the server stops reading (D7: 60).
    pub sync_per_second: u32,
    /// Awareness messages per second and socket; over it they are dropped (D7: 10).
    pub awareness_per_second: u32,
    /// Continuous throttling for this long closes the socket with 1008 (D7: 10 s).
    pub throttle_close_after: Duration,
    /// Messages a socket may have queued before it is closed with 4008 (ADR-0005: 2,000).
    pub out_queue_frames: usize,
    /// Bytes a socket may have queued before it is closed with 4008 (16 MiB; sync frames are
    /// larger than `/api/v1/ws`'s).
    pub out_queue_bytes: usize,
    /// The largest awareness frame that is relayed (D9: 8 KB).
    pub awareness_max_bytes: usize,
    /// How long a server operation request may wait for the leader (D10: 10 s, database time).
    pub request_deadline: Duration,
    /// How often the leader looks for queued requests besides the notification (D10: 1 s).
    pub request_poll_interval: Duration,
    /// Test seams; `None` in production.
    pub hooks: Option<Arc<dyn CollabHooks>>,
    /// What a flush tells the projection job's enqueuer.
    pub projection: Arc<dyn ProjectionTrigger>,
}

impl std::fmt::Debug for CollabConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CollabConfig")
            .field("poll_interval", &self.poll_interval)
            .field("flush_interval", &self.flush_interval)
            .field("hooks", &self.hooks.is_some())
            .finish_non_exhaustive()
    }
}

impl Default for CollabConfig {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_secs(2),
            heartbeat_interval: Duration::from_secs(2),
            heartbeat_timeout: Duration::from_secs(5),
            flush_interval: Duration::from_millis(250),
            flush_row_bytes: 2 * 1024 * 1024,
            retry_initial: Duration::from_millis(250),
            retry_max: Duration::from_secs(5),
            fail_close_after: Duration::from_secs(30),
            max_update_bytes: 2 * 1024 * 1024,
            max_first_sync_bytes: 20 * 1024 * 1024,
            soft_doc_bytes: 5 * 1024 * 1024,
            hard_doc_bytes: 20 * 1024 * 1024,
            idle_unload: Duration::from_secs(60),
            memory_budget: 2 * 1024 * 1024 * 1024,
            load_lock_timeout: Duration::from_secs(30),
            graceful_flush_timeout: Duration::from_secs(10),
            retry_after_secs: 1,
            mailbox: 1024,
            ping_interval: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(45),
            sync_per_second: 60,
            awareness_per_second: 10,
            throttle_close_after: Duration::from_secs(10),
            out_queue_frames: 2_000,
            out_queue_bytes: 16 * 1024 * 1024,
            awareness_max_bytes: 8 * 1024,
            request_deadline: Duration::from_secs(10),
            request_poll_interval: Duration::from_secs(1),
            hooks: None,
            projection: Arc::new(NoProjection),
        }
    }
}
