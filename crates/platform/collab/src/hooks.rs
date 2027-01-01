//! Module seams: test hooks and the flush hook ([`CollabHooks`]), the normalizer
//! ([`DocumentHook`]) and the handler of queued requests ([`RequestHandler`]).

use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use yrs::Doc;

use crate::authority::{DocId, Need};
use crate::caller::Caller;
use crate::error::CollabError;
use crate::ops::OpError;
use crate::store::CollabStore;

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

/// What a flush tells [`CollabHooks::after_flush`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlushEvent {
    /// The document.
    pub doc: DocId,
    /// The highest update `seq` the flush wrote.
    pub doc_seq: i64,
    /// Whether people changed the document (as opposed to a server operation).
    pub human: bool,
}

/// How many people have a document open, from its authoritative sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SessionCounts {
    /// Distinct users with at least one session, however many tabs each has open.
    pub viewers: u32,
    /// Distinct users with at least one session that may write.
    pub editors: u32,
}

/// Fault injection, pauses and the flush hook. Production uses the defaults, except a module that
/// needs [`after_flush`](Self::after_flush) (Notes: enqueue its projection job).
///
/// # Semantics
///
/// Every method has a no-op default. Methods that run in a transaction run **inside the leader's
/// fenced transaction** (epoch already checked), so what they write commits or rolls back with the
/// flush.
#[async_trait]
pub trait CollabHooks: Send + Sync {
    /// Called inside the fenced flush transaction, after the rows are written and before `COMMIT`.
    /// An `Err` rolls the flush back (it counts as a failure that certainly did not commit, and
    /// is retried). Must not commit or roll back `tx`.
    ///
    /// # Errors
    /// [`CollabError::Hook`] (or any error) to refuse the flush.
    async fn after_flush(&self, _tx: &mut Tx, _event: &FlushEvent) -> Result<(), CollabError> {
        Ok(())
    }

    /// Runs inside the write transaction, after the rows are inserted and before `COMMIT`; a
    /// test blocks here to hold a transaction open.
    async fn before_commit(&self, _site: CommitSite, _doc: DocId) {}

    /// What `COMMIT` does for this transaction.
    fn commit_fault(&self, _site: CommitSite, _doc: DocId) -> CommitFault {
        CommitFault::None
    }

    /// Runs in a compaction right after it took its locks.
    async fn after_compact_lock(&self, _doc: DocId) {}

    /// Runs in the actor before a queued server operation locks its request row: a test holds the
    /// operation here while the caller abandons the request.
    async fn before_request_lock(&self, _doc: DocId) {}

    /// Whether the access notifications are swallowed, so that only the periodic check repairs a
    /// stale session ("missed notifications").
    fn suppress_access_notices(&self) -> bool {
        false
    }

    /// Whether a socket of `user` stops writing its queued messages: a test uses it to hold
    /// messages in the queue while access changes.
    fn hold_outbound(&self, _user: Uuid) -> bool {
        false
    }

    /// Called from the document actor when its session membership changes (a join or a leave)
    /// and every [`session_report_interval`](Self::session_report_interval) while sessions are
    /// open. Synchronous and cheap: a module that writes spawns the write. The default does
    /// nothing, so a module that does not count viewers (Notes) pays nothing.
    fn sessions_changed(&self, _doc: DocId, _counts: SessionCounts) {}

    /// Waits until everything has ended that the module still writes by itself, such as what
    /// [`sessions_changed`](Self::sessions_changed) began. Called when every document has ended.
    /// A stop that does not see the end of it in time is not a clean one
    /// ([`NotSaved`](crate::NotSaved)).
    async fn finish(&self) {}

    /// How often [`sessions_changed`](Self::sessions_changed) repeats while sessions stay open.
    fn session_report_interval(&self) -> Duration {
        Duration::from_secs(60)
    }

    /// Runs in a socket's join after its access verdict and before the document is loaded: a
    /// test stalls the join here while access changes.
    async fn before_join(&self, _doc: DocId, _user: Uuid) {}
}

/// The module's normalizer (ADR-0101 section 2), run **in the document actor** on the live
/// document.
///
/// # Semantics
///
/// * [`on_load`](Self::on_load) runs once after the document is loaded; [`after_update`]
///   (Self::after_update) runs after every client update the actor applied.
/// * A hook repairs the document by transacting on it with a system origin. The runtime buffers
///   the resulting update and persists it with the next flush like any other update, and
///   broadcasts it to **all** sessions, including the client whose update triggered it.
/// * Hooks are synchronous and must be fast and deterministic; they never touch the database and
///   must be idempotent (a repaired document needs no second repair).
/// * `origin` is `None` for [`on_load`](Self::on_load) and for updates that came from the server.
/// * A module that must enforce limits on live client frames opts in with
///   [`validates_updates`](Self::validates_updates) and implements
///   [`validate_update`](Self::validate_update): it sees the merged candidate **before** the
///   update is applied to the live document, persisted or broadcast.
pub trait DocumentHook: Send + Sync {
    /// Runs after the document is loaded.
    fn on_load(&self, doc: &mut Doc);

    /// Runs after a client update was applied; `origin` names the client that sent it.
    fn after_update(&self, doc: &mut Doc, origin: Option<i64>);

    /// Whether [`validate_update`](Self::validate_update) must run. The default is `false`, so a
    /// module that does not validate (Notes) pays nothing: the runtime builds the candidate
    /// document only when this is `true`.
    fn validates_updates(&self) -> bool {
        false
    }

    /// Checks a client update before it is accepted. `live` is the document as it is; `candidate`
    /// is a private copy of it with the update already applied. `Err` refuses the frame: the
    /// runtime drops it (nothing is applied, persisted or relayed) and ends the sending session
    /// with `closed: resync`. The check must be deterministic and fast, never touch the database,
    /// and refuse only what the update makes worse (a document already over a limit still
    /// accepts the changes that shrink it). The message is for logs and must not hold content.
    ///
    /// # Errors
    /// A short reason when the candidate breaks the module's limits.
    fn validate_update(&self, _live: &Doc, _candidate: &Doc) -> Result<(), String> {
        Ok(())
    }
}

/// A synthetic awareness state a handled request shows for a short time (an agent's cursor while
/// it edits). It is relayed to every session and removed after `lifetime`; never persisted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntheticAwareness {
    /// The (made-up) Yjs client id of the state.
    pub client: u64,
    /// The awareness state, as JSON.
    pub json: String,
    /// How long it stays.
    pub lifetime: Duration,
}

/// What a handled request produced.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HandledRequest {
    /// The request's result, stored in the request row (as `{"ok": result}`) in the same
    /// transaction.
    pub result: Value,
    /// A Yjs v1 update to apply to the live document **only after** the transaction committed
    /// (and to persist: the handler has already written its row).
    pub update: Option<Vec<u8>>,
    /// The `seq` of the row the handler wrote for `update` (through
    /// [`RequestCx::store`]), so the live document's version moves with it.
    pub doc_seq: Option<i64>,
    /// Synthetic awareness states to show after the commit.
    pub awareness: Vec<SyntheticAwareness>,
}

impl HandledRequest {
    /// A handled request with only a result (nothing written to the document).
    #[must_use]
    pub fn result(result: Value) -> Self {
        Self {
            result,
            ..Self::default()
        }
    }
}

/// What a [`RequestHandler`] is given, beyond the transaction.
pub struct RequestCx<'a> {
    /// The module's store: a handler that changes the document appends its update row with
    /// [`CollabStore::append_updates`] in the request's transaction.
    pub store: &'a dyn CollabStore,
    /// The document.
    pub doc: DocId,
    /// The request's module-defined kind.
    pub kind: &'a str,
    /// The request's body.
    pub body: &'a Value,
    /// Who asks.
    pub caller: &'a Caller,
    /// The actor's live document, read-only for the handler (it may fork it to compute an
    /// update); it changes only through [`HandledRequest::update`] after commit.
    pub live: &'a Doc,
    /// The highest `seq` the live document includes (everything clients wrote is saved first).
    pub doc_seq: i64,
    /// Whether people edited in the last 60 s, when the actor knows; `None` when it does not (a
    /// freshly loaded document: the handler asks the database).
    pub people_active: Option<bool>,
    /// The time of the request, from the runtime's clock.
    pub now: Timestamp,
    /// The `doc_request` row this request came through, `None` for a call in the leader process.
    pub request: Option<Uuid>,
}

/// Runs a queued request of a module-defined `kind` inside the leader's document actor.
///
/// # Semantics
///
/// * The runtime calls [`need`](Self::need) first. With `Some(need)` it checks it through
///   [`CollabAuthority::authorize_in_tx`](crate::CollabAuthority::authorize_in_tx) in the fenced
///   transaction; `None` skips authorization (the handler authorizes itself).
/// * The fenced transaction begins as the **caller's** actor, takes the document's write barrier
///   and claims the request row (`claim_request`) before [`handle`](Self::handle) runs: at most
///   once, never after the caller abandoned. Every request, read-only ones included, runs in
///   such a transaction.
/// * [`handle`](Self::handle) writes through `tx`, must not commit or roll back, and returns the
///   result. An `Err` rolls the transaction back; a definitive refusal is recorded as the
///   request's result (`Unavailable` and `Uncertain` are not: the request stays for a retry).
#[async_trait]
pub trait RequestHandler: Send + Sync {
    /// What `kind` needs on the document, or `None` for no check.
    fn need(&self, kind: &str) -> Option<Need>;

    /// Handles one request.
    ///
    /// # Errors
    /// [`OpError`]: [`OpError::Refused`] or [`OpError::Rejected`] with a message safe to show the
    /// caller, [`OpError::Unavailable`] when a statement failed and nothing was decided.
    async fn handle(&self, tx: &mut Tx, cx: &RequestCx<'_>) -> Result<HandledRequest, OpError>;
}
