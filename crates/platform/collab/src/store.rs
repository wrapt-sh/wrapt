//! [`CollabStore`]: every SQL statement of the collaboration runtime, behind methods, over the
//! module's own tables. The runtime never names a table.
//!
//! The canonical table shape (`doc_update`, `doc_snapshot`, `collab_leader`, `doc_client`,
//! `doc_request`) is what `PgCollabStore` implements (a later task); a module with other tables
//! implements this trait itself.

use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_db::{Schema, Tx};

use crate::authority::DocId;
use crate::error::CollabError;

/// One stored update row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateRow {
    /// The row's sequence number, increasing in commit order per document.
    pub seq: i64,
    /// A Yjs v1 update.
    pub bytes: Vec<u8>,
}

/// A stored snapshot: the document's state folded up to `upto_seq`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSnapshot {
    /// The highest update `seq` folded in (0 for an empty snapshot).
    pub upto_seq: i64,
    /// The zstd-compressed Yjs v1 state; empty for an empty snapshot.
    pub state: Vec<u8>,
}

/// A document as the store holds it: the snapshot and the updates after it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoredDoc {
    /// The snapshot, when there is one.
    pub snapshot: Option<StoredSnapshot>,
    /// Updates with `seq` greater than the snapshot's `upto_seq`, in `seq` order.
    pub updates: Vec<UpdateRow>,
}

/// One merged row a flush appends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppendRow {
    /// A Yjs v1 update (the merge of buffered client updates).
    pub bytes: Vec<u8>,
    /// The people and agents whose changes the row holds.
    pub actor_ids: Vec<Uuid>,
    /// The agent edit this row belongs to, when a server operation wrote it.
    pub agent_edit_id: Option<Uuid>,
}

/// Which Yjs client id was seen for which actor (attribution hints, one row per client).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientHint {
    /// The Yjs client id.
    pub client_id: i64,
    /// The actor that used it.
    pub actor_id: Uuid,
}

/// A request to queue.
#[derive(Debug, Clone, PartialEq)]
pub struct NewRequest {
    /// The request id.
    pub id: Uuid,
    /// The document.
    pub doc: DocId,
    /// The module-defined kind that selects the [`RequestHandler`](crate::RequestHandler) branch.
    pub kind: String,
    /// The request body (module-defined JSON).
    pub body: Value,
    /// The caller, as [`Caller::to_json`](crate::Caller::to_json) wrote it.
    pub caller: Value,
    /// The deadline, in seconds of **database** time from the insert.
    pub deadline_secs: f64,
}

/// A queued request as the leader reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct QueuedRequest {
    /// The document.
    pub doc: DocId,
    /// The kind.
    pub kind: String,
    /// The body.
    pub body: Value,
    /// The caller JSON.
    pub caller: Value,
}

/// What compaction considers a candidate document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CandidateRule {
    /// More update rows than this after the snapshot.
    pub rows: i64,
    /// More update bytes than this after the snapshot.
    pub bytes: i64,
    /// A newest row created before this instant.
    pub idle_before: Timestamp,
    /// The most documents to return.
    pub limit: i64,
}

/// Which rows compaction may fold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoldWindow {
    /// The snapshot's current `upto_seq` (rows must be greater).
    pub after_seq: i64,
    /// The highest `seq` that may be folded ([`CollabStore::compaction_watermark`]).
    pub watermark: i64,
    /// Only rows created at or before this instant fold, and never past a younger row.
    pub older_than: Timestamp,
}

/// The module's tables, as the runtime needs them.
///
/// # Transactions and fencing
///
/// * Methods taking `&mut Tx` run **inside a transaction the runtime began** and never begin,
///   commit or roll back on their own. Which transaction it is is part of each method's contract:
///   a *fenced* transaction (the leader's epoch was checked with
///   [`current_epoch_shared`](Self::current_epoch_shared) first), a *compaction* transaction
///   (serialised by [`lock_compaction`](Self::lock_compaction); needs no leader) or a *system*
///   transaction (reads and queue bookkeeping by non-leaders).
/// * All writes of the leader (`append_updates`, `upsert_client_hints`, `finish_request`) happen in
///   a fenced transaction, so after a takeover no write of a former leader can commit.
/// * Methods taking `&mut PgConnection` run on a connection the runtime owns, outside any of the
///   store's transactions.
/// * A store must fail with [`CollabError::DocGone`] when a write names a document that does not
///   exist (a foreign-key violation), never with [`CollabError::Db`].
/// * Document contents are never logged.
#[async_trait]
pub trait CollabStore: Send + Sync {
    /// The schema the module's tables live in. Transactions begin as its role
    /// (`Tx::begin(db, store.schema(), cx)`); the advisory-lock keys and the leader row use its
    /// name as the namespace, so each module has its own lock, leader row and actors in one
    /// process (ADR-0101).
    fn schema(&self) -> Schema;

    /// The `NOTIFY` channel a caller of a queued request notifies after inserting (Notes:
    /// `notes_doc_request`). The leader `LISTEN`s on it to wake the dispatcher.
    fn request_channel(&self) -> &str;

    // ---- Leader election (leader.rs) --------------------------------------------------------

    /// The key of the leader's process-wide advisory lock: the runtime runs
    /// `pg_try_advisory_lock(hashtextextended(<this>, 0))` on a dedicated connection. Default:
    /// `<schema>.collab`.
    fn leader_lock_key(&self) -> String {
        format!("{}.collab", self.schema())
    }

    /// Takes the next leader epoch: upserts the leader row with `epoch = epoch + 1` (1 when
    /// absent), recording `instance` and `acquired_at`, and returns the new epoch. Runs in its own
    /// system transaction that the runtime commits. The row lock it takes waits for in-flight
    /// fenced writes of the previous leader.
    ///
    /// # Errors
    /// [`CollabError::Db`].
    async fn take_epoch(
        &self,
        tx: &mut Tx,
        instance: &str,
        now: Timestamp,
    ) -> Result<i64, CollabError>;

    /// The fence: reads the current epoch with a **shared** row lock (`FOR SHARE`), as the first
    /// statement of every fenced transaction. `None` when no leader row exists. The runtime
    /// aborts the transaction unless the value equals the epoch it holds.
    ///
    /// # Errors
    /// [`CollabError::Db`].
    async fn current_epoch_shared(&self, tx: &mut Tx) -> Result<Option<i64>, CollabError>;

    // ---- Locks ------------------------------------------------------------------------------

    /// The document's **write barrier**, exclusive and transaction-scoped
    /// (`pg_advisory_xact_lock(hashtextextended('<ns>.doc:' || id, 0))`). Taken in a fenced
    /// transaction before it writes the document (flush, server operation). Held until commit.
    ///
    /// # Errors
    /// [`CollabError::Db`].
    async fn lock_doc_write(&self, tx: &mut Tx, doc: DocId) -> Result<(), CollabError>;

    /// Takes the same lock **shared** and session-scoped on `conn`
    /// (`pg_advisory_lock_shared`), before the loader's read transaction starts, so the snapshot
    /// is taken after any write transaction of a retired actor finished. The runtime has set
    /// `lock_timeout` on `conn`; a timeout (SQLSTATE `55P03`) must surface as
    /// [`CollabError::Timeout`].
    ///
    /// # Errors
    /// [`CollabError::Timeout`] or [`CollabError::Db`].
    async fn lock_doc_read(&self, conn: &mut PgConnection, doc: DocId) -> Result<(), CollabError>;

    /// Releases [`lock_doc_read`](Self::lock_doc_read); returns whether the lock was held. The
    /// runtime closes a connection whose unlock did not return `true`.
    ///
    /// # Errors
    /// [`CollabError::Db`].
    async fn unlock_doc_read(
        &self,
        conn: &mut PgConnection,
        doc: DocId,
    ) -> Result<bool, CollabError>;

    /// Serialises overlapping compactions of one document
    /// (`pg_advisory_xact_lock(hashtextextended('<ns>.compact:' || id, 0))`).
    ///
    /// # Errors
    /// [`CollabError::Db`].
    async fn lock_compaction(&self, tx: &mut Tx, doc: DocId) -> Result<(), CollabError>;

    // ---- Load (loader.rs) -------------------------------------------------------------------

    /// Whether the document exists and is live (not trashed). A missing or trashed document
    /// refuses to load. Runs inside the loader's `REPEATABLE READ` read-only transaction, so it
    /// and [`load_stored`](Self::load_stored) see one snapshot.
    ///
    /// # Errors
    /// [`CollabError::Db`].
    async fn doc_live(&self, conn: &mut PgConnection, doc: DocId) -> Result<bool, CollabError>;

    /// The snapshot (if any) and every update after it, in `seq` order, in the same read
    /// transaction as [`doc_live`](Self::doc_live).
    ///
    /// # Errors
    /// [`CollabError::Db`].
    async fn load_stored(
        &self,
        conn: &mut PgConnection,
        doc: DocId,
    ) -> Result<StoredDoc, CollabError>;

    // ---- Flush (actor.rs) -------------------------------------------------------------------

    /// Appends one row per entry of `rows` in order, stamped `now`, and returns the highest
    /// `seq` written. Runs in a **fenced** transaction after [`lock_doc_write`](Self::lock_doc_write).
    ///
    /// # Errors
    /// [`CollabError::DocGone`] when the document does not exist; [`CollabError::Db`].
    async fn append_updates(
        &self,
        tx: &mut Tx,
        doc: DocId,
        rows: &[AppendRow],
        now: Timestamp,
    ) -> Result<i64, CollabError>;

    /// Upserts the client-id hints (`client_id` to `actor_id`, `seen_at = now`), one row per
    /// client, in the flush's fenced transaction.
    ///
    /// # Errors
    /// [`CollabError::DocGone`]; [`CollabError::Db`].
    async fn upsert_client_hints(
        &self,
        tx: &mut Tx,
        doc: DocId,
        hints: &[ClientHint],
        now: Timestamp,
    ) -> Result<(), CollabError>;

    // ---- Compaction (compact.rs) ------------------------------------------------------------

    /// The highest `seq` that may be folded into the snapshot: the point up to which the module
    /// has consumed the rows (Notes: its projection's `doc_seq`, 0 when none exists yet). A module
    /// without projection returns the document's latest `seq`. `None` or 0 folds nothing.
    /// Runs in the compaction transaction.
    ///
    /// # Errors
    /// [`CollabError::Db`].
    async fn compaction_watermark(
        &self,
        tx: &mut Tx,
        doc: DocId,
    ) -> Result<Option<i64>, CollabError>;

    /// Inserts an empty snapshot (`upto_seq = 0`, empty state) when none exists
    /// (`ON CONFLICT DO NOTHING`), so it can be locked.
    ///
    /// # Errors
    /// [`CollabError::DocGone`] when the document does not exist; [`CollabError::Db`].
    async fn ensure_snapshot(
        &self,
        tx: &mut Tx,
        doc: DocId,
        now: Timestamp,
    ) -> Result<(), CollabError>;

    /// Reads the snapshot and locks it (`FOR UPDATE`) for the rest of the transaction.
    ///
    /// # Errors
    /// [`CollabError::Db`] (also when it is absent: [`ensure_snapshot`](Self::ensure_snapshot)
    /// ran first).
    async fn snapshot_for_update(
        &self,
        tx: &mut Tx,
        doc: DocId,
    ) -> Result<StoredSnapshot, CollabError>;

    /// The update rows compaction may fold, in `seq` order: `seq > after_seq`, `seq <= watermark`,
    /// created at or before `older_than`, and with `seq` below the lowest younger row
    /// (so the folded run is contiguous).
    ///
    /// # Errors
    /// [`CollabError::Db`].
    async fn updates_to_fold(
        &self,
        tx: &mut Tx,
        doc: DocId,
        window: FoldWindow,
    ) -> Result<Vec<UpdateRow>, CollabError>;

    /// Writes the folded state: sets `upto_seq`, `state` (zstd), `state_vector` and `created_at`
    /// **only when** the stored `upto_seq` is lower than `upto_seq`. Returns whether it wrote
    /// (the snapshot is never lowered).
    ///
    /// # Errors
    /// [`CollabError::Db`].
    async fn write_snapshot(
        &self,
        tx: &mut Tx,
        doc: DocId,
        upto_seq: i64,
        state: &[u8],
        state_vector: &[u8],
        now: Timestamp,
    ) -> Result<bool, CollabError>;

    /// Deletes exactly the folded rows.
    ///
    /// # Errors
    /// [`CollabError::Db`].
    async fn delete_updates(
        &self,
        tx: &mut Tx,
        doc: DocId,
        seqs: &[i64],
    ) -> Result<(), CollabError>;

    /// Documents worth compacting: more rows than `rule.rows` or more bytes than `rule.bytes`
    /// after the snapshot, or a newest row before `rule.idle_before`; at most `rule.limit`.
    /// Runs in a read-only system transaction.
    ///
    /// # Errors
    /// [`CollabError::Db`].
    async fn compaction_candidates(
        &self,
        tx: &mut Tx,
        rule: CandidateRule,
    ) -> Result<Vec<DocId>, CollabError>;

    // ---- Request queue (requests.rs, ops.rs) ------------------------------------------------

    /// Inserts a request with `deadline = now() + deadline_secs` (database time) and notifies
    /// [`request_channel`](Self::request_channel) with the id, in the caller's system
    /// transaction. Returns the seconds of deadline remaining (database time).
    ///
    /// # Errors
    /// [`CollabError::Db`].
    async fn enqueue_request(&self, tx: &mut Tx, request: &NewRequest) -> Result<f64, CollabError>;

    /// Ids of requests with no result and a deadline in the future, oldest first, at most
    /// `limit`. System read-only transaction on the leader.
    ///
    /// # Errors
    /// [`CollabError::Db`].
    async fn pending_requests(&self, tx: &mut Tx, limit: i64) -> Result<Vec<Uuid>, CollabError>;

    /// Reads a request that still has no result and a future deadline; `None` otherwise.
    ///
    /// # Errors
    /// [`CollabError::Db`].
    async fn load_request(
        &self,
        tx: &mut Tx,
        id: Uuid,
    ) -> Result<Option<QueuedRequest>, CollabError>;

    /// Claims a request: locks its row (`FOR UPDATE`) when it has no result and a deadline in the
    /// future; returns `false` when it was abandoned, finished or expired. Runs in the **fenced**
    /// transaction of the operation, after [`lock_doc_write`](Self::lock_doc_write), so the
    /// request is applied at most once and never after its caller abandoned it.
    ///
    /// # Errors
    /// [`CollabError::Db`].
    async fn claim_request(&self, tx: &mut Tx, id: Uuid) -> Result<bool, CollabError>;

    /// Records the result of a request that has none yet (`result IS NULL`), sets `finished_at`,
    /// and notifies the reply channel with the id. In the same **fenced** transaction as the
    /// effect it reports (or alone, for a refusal).
    ///
    /// # Errors
    /// [`CollabError::Db`].
    async fn finish_request(
        &self,
        tx: &mut Tx,
        id: Uuid,
        result: &Value,
    ) -> Result<(), CollabError>;

    /// The caller gives up: sets `{"abandoned": true}` on a request that has no result; returns
    /// whether this call won. Winning means the leader can never apply it. System transaction
    /// that the runtime commits.
    ///
    /// # Errors
    /// [`CollabError::Db`].
    async fn abandon_request(&self, tx: &mut Tx, id: Uuid) -> Result<bool, CollabError>;

    /// The request's result, `None` while it has none (or the row is gone).
    ///
    /// # Errors
    /// [`CollabError::Db`].
    async fn request_result(&self, tx: &mut Tx, id: Uuid) -> Result<Option<Value>, CollabError>;

    /// Deletes request rows created more than `older_than` ago (housekeeping); returns the count.
    ///
    /// # Errors
    /// [`CollabError::Db`].
    async fn purge_requests(&self, tx: &mut Tx, older_than: Duration) -> Result<u64, CollabError>;
}
