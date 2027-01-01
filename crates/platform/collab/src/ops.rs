//! Server-side operations on a live document from any process (plan D10, ADR-0032 Decision 4 as
//! replaced): the generic part of the Notes `ops` module.
//!
//! # The request framework
//!
//! An operation is a [`DocRequest`] (a module-defined `kind` and a JSON body) that runs **inside
//! the document's actor on the leader**, with the live document at hand, after everything clients
//! wrote has been saved. The module's [`RequestHandler`](crate::RequestHandler) does the work; the
//! runtime wraps it in the fenced transaction. The caller is a [`Caller`]: the actor and the
//! (serialized) principal on whose behalf it runs.
//!
//! * In the leader process [`DocOps::call`] sends the request to the actor's mailbox.
//! * Elsewhere (a worker's reconciler, a standby replica) it inserts a `doc_request` row
//!   ([`CollabStore::enqueue_request`]: deadline = database `now()` plus
//!   [`CollabConfig::request_deadline`](crate::CollabConfig), and a notification) and polls the
//!   row. The leader's dispatcher (`requests.rs`) listens, polls every second, and hands the
//!   request to the actor. Its write transaction claims the request row (no result, deadline in
//!   the future), writes the effect and the result together, commits, and notifies the reply
//!   channel.
//! * The caller waits until the deadline plus one second, then abandons
//!   ([`CollabStore::abandon_request`]). Winning means nothing was or will be applied (the
//!   leader's claim fails afterwards); losing means the result is there. That is the exactly-once
//!   fence for abandoned calls.
//! * An uncertain commit retires the actor and writes no result; the caller abandons or times out.
//!
//! Local and queued calls take the same path inside the actor, so the caller's access is checked
//! with [`CollabAuthority::authorize_in_tx`](crate::CollabAuthority::authorize_in_tx) in the fenced
//! transaction for both.
//!
//! Document contents are never logged.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_db::{Db, Tx};
use yrs::Doc;

use crate::actor::Shared;
use crate::authority::{AuthzError, DocId};
use crate::caller::Caller;
use crate::error::CollabError;
use crate::hooks::{CommitFault, CommitSite, RequestCx, SyntheticAwareness};
use crate::leader::{CollabRuntime, FencedTx, LeaderState};
use crate::registry::OpenError;
use crate::store::{CollabStore, NewRequest};

/// A server operation: the module-defined `kind` that selects the handler's branch and its JSON
/// body. The module wraps this in its own typed requests.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocRequest {
    /// The kind (stored in `doc_request.kind`).
    pub kind: String,
    /// The body.
    pub body: Value,
}

impl DocRequest {
    /// A request.
    #[must_use]
    pub fn new(kind: impl Into<String>, body: Value) -> Self {
        Self {
            kind: kind.into(),
            body,
        }
    }
}

/// Why an operation did not complete. The serialized form (tagged by `code`) is what a refusal
/// stores in the request row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum OpError {
    /// No leader answered in time, or the actor ended. Nothing was applied, unless the outcome
    /// of a commit is unknown: retry with the same request, whose ledger row settles it.
    #[error("the collaboration leader is unavailable")]
    Unavailable,
    /// The document does not exist or the caller cannot read it.
    #[error("the document does not exist or cannot be read")]
    NotFound,
    /// The caller may read the document but not do this to it.
    #[error("the caller may not do this to the document")]
    Forbidden,
    /// The module is turned off.
    #[error("the module is turned off")]
    Disabled,
    /// The operation refused for its own reason.
    #[error("refused: {message}")]
    Refused {
        /// What was wrong.
        message: String,
    },
    /// A module-defined refusal with structured detail (Notes: stale, conflict, fenced, rate
    /// limited, bad operations). Nothing was applied.
    #[error("rejected ({reason}): {message}")]
    Rejected {
        /// A short machine-readable reason of the module's own.
        reason: String,
        /// What was wrong, safe to show.
        message: String,
        /// Structured detail for the caller (module-defined JSON; `null` for none).
        #[serde(default)]
        current: Value,
    },
    /// The request was abandoned by its caller before it ran (internal).
    #[error("the request was abandoned")]
    Abandoned,
    /// A commit's outcome is unknown; the actor retired (internal; callers see `Unavailable`).
    #[error("the outcome of the write is unknown")]
    Uncertain,
}

impl OpError {
    /// What a caller outside the leader sees: an uncertain or abandoned request is unavailable.
    #[must_use]
    pub fn for_caller(self) -> Self {
        match self {
            Self::Uncertain | Self::Abandoned => Self::Unavailable,
            other => other,
        }
    }
}

impl From<AuthzError> for OpError {
    fn from(error: AuthzError) -> Self {
        match error {
            AuthzError::NotFound => Self::NotFound,
            AuthzError::Disabled => Self::Disabled,
            AuthzError::Forbidden => Self::Forbidden,
            AuthzError::Unavailable => Self::Unavailable,
        }
    }
}

impl From<CollabError> for OpError {
    fn from(error: CollabError) -> Self {
        match error {
            CollabError::DocGone => Self::NotFound,
            other => {
                tracing::warn!(error = %other, "a request statement failed");
                Self::Unavailable
            }
        }
    }
}

/// What the actor hands to [`execute`].
pub(crate) struct ExecInput<'a> {
    pub(crate) doc_id: DocId,
    pub(crate) live: &'a Doc,
    pub(crate) doc_seq: i64,
    pub(crate) people_active: Option<bool>,
    pub(crate) row: Option<Uuid>,
    pub(crate) caller: &'a Caller,
    pub(crate) request: &'a DocRequest,
}

/// What came out of one request.
pub(crate) struct Executed {
    pub(crate) result: Result<Value, OpError>,
    /// To apply to the live document after the commit (`Ok` only).
    pub(crate) update: Option<Vec<u8>>,
    /// The `seq` of the row written for `update`.
    pub(crate) doc_seq: Option<i64>,
    /// Synthetic awareness states to show (`Ok` only).
    pub(crate) awareness: Vec<SyntheticAwareness>,
    /// The commit's outcome is unknown: the actor must retire.
    pub(crate) retire: bool,
}

impl Executed {
    fn failed(error: OpError) -> Self {
        Self {
            result: Err(error),
            update: None,
            doc_seq: None,
            awareness: Vec::new(),
            retire: false,
        }
    }
}

/// Begins the request's fenced transaction as the caller, takes the document's write barrier,
/// claims the request row and checks the caller's access.
async fn begin(
    shared: &Shared,
    input: &ExecInput<'_>,
    need: Option<crate::Need>,
) -> Result<FencedTx, OpError> {
    let store = shared.deps.store.as_ref();
    let doc = input.doc_id;
    if input.row.is_some()
        && let Some(hooks) = &shared.config.hooks
    {
        hooks.before_request_lock(doc).await;
    }
    let clock = Arc::clone(shared.fence.clock());
    let cx = Ctx::builder(
        input.caller.actor().clone(),
        input.caller.principal().clone(),
        clock,
    )
    .build()
    .map_err(|error| {
        tracing::warn!(%doc, %error, "an operation's context cannot be built");
        OpError::Unavailable
    })?;
    let mut tx = shared.fence.begin_as(&cx).await.map_err(|error| {
        tracing::warn!(%doc, %error, "an operation cannot begin");
        OpError::Unavailable
    })?;
    let checked = check(shared, store, input, need, &mut tx).await;
    match checked {
        Ok(()) => Ok(tx),
        Err(error) => {
            let _ = tx.rollback().await;
            Err(error)
        }
    }
}

async fn check(
    shared: &Shared,
    store: &dyn CollabStore,
    input: &ExecInput<'_>,
    need: Option<crate::Need>,
    tx: &mut FencedTx,
) -> Result<(), OpError> {
    let doc = input.doc_id;
    store.lock_doc_write(tx, doc).await?;
    if let Some(row) = input.row
        && !store.claim_request(tx, row).await?
    {
        return Err(OpError::Abandoned);
    }
    if let Some(need) = need {
        shared
            .deps
            .authority
            .authorize_in_tx(tx, input.caller.principal(), doc, need)
            .await?;
    }
    Ok(())
}

/// Runs `input.request` through the module's handler (see the module documentation).
pub(crate) async fn execute(shared: &Shared, input: ExecInput<'_>) -> Executed {
    let Some(handler) = shared.config.request_handler.clone() else {
        return Executed::failed(OpError::Refused {
            message: "this module handles no requests".to_owned(),
        });
    };
    let doc = input.doc_id;
    let kind = input.request.kind.as_str();
    let mut tx = match begin(shared, &input, handler.need(kind)).await {
        Ok(tx) => tx,
        Err(error) => return Executed::failed(error),
    };
    let store = shared.deps.store.as_ref();
    let cx = RequestCx {
        store,
        doc,
        kind,
        body: &input.request.body,
        caller: input.caller,
        live: input.live,
        doc_seq: input.doc_seq,
        people_active: input.people_active,
        now: shared.fence.clock().now(),
        request: input.row,
    };
    let handled = match handler.handle(&mut tx, &cx).await {
        Ok(handled) => handled,
        Err(error) => {
            let _ = tx.rollback().await;
            return Executed::failed(error);
        }
    };
    if let Some(row) = input.row
        && let Err(error) = store
            .finish_request(&mut tx, row, &json!({ "ok": handled.result }))
            .await
    {
        let _ = tx.rollback().await;
        tracing::warn!(%doc, %error, "a result cannot be recorded");
        return Executed::failed(OpError::Unavailable);
    }
    let mut fault = CommitFault::None;
    if let Some(hooks) = &shared.config.hooks {
        hooks.before_commit(CommitSite::Operation, doc).await;
        fault = hooks.commit_fault(CommitSite::Operation, doc);
    }
    if fault == CommitFault::FailBeforeCommit {
        let _ = tx.rollback().await;
        return Executed::failed(OpError::Unavailable);
    }
    let committed = match tx.commit().await {
        Ok(()) => fault != CommitFault::FailAfterCommit,
        Err(error) => {
            tracing::warn!(%doc, %error, "an operation's commit failed; the outcome is unknown");
            false
        }
    };
    if !committed {
        return Executed {
            retire: true,
            ..Executed::failed(OpError::Uncertain)
        };
    }
    Executed {
        result: Ok(handled.result),
        update: handled.update,
        doc_seq: handled.doc_seq,
        awareness: handled.awareness,
        retire: false,
    }
}

/// Records a definitive refusal as the request's result, in a fenced transaction of this leader
/// (only while it has none: the store's `finish_request` guards on `result IS NULL`).
pub(crate) async fn refuse(runtime: &CollabRuntime, id: Uuid, error: &OpError) {
    let Ok(result) = serde_json::to_value(error) else {
        return;
    };
    let Ok(mut tx) = runtime.fence().begin().await else {
        return;
    };
    let store = runtime.deps().store.as_ref();
    if store.finish_request(&mut tx, id, &result).await.is_err() {
        let _ = tx.rollback().await;
        return;
    }
    let _ = tx.commit().await;
}

/// The caller's side of server operations (plan D10): the mailbox in the leader process, the
/// `doc_request` queue everywhere else.
#[derive(Clone)]
pub struct DocOps {
    db: Db,
    clock: Arc<dyn Clock>,
    store: Arc<dyn CollabStore>,
    runtime: Option<CollabRuntime>,
    /// Whether another process may hold the documents.
    queue: bool,
    deadline: Duration,
}

/// How long [`DocOps::in_process`] waits for the runtime that just starts.
const STARTING: Duration = Duration::from_secs(2);

impl std::fmt::Debug for DocOps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DocOps")
            .field("local_runtime", &self.runtime.is_some())
            .finish_non_exhaustive()
    }
}

impl DocOps {
    /// Operations through `runtime` (its leader serves them when this process leads) with the
    /// runtime's request deadline.
    #[must_use]
    pub fn with_runtime(runtime: CollabRuntime) -> Self {
        let deps = runtime.deps();
        Self {
            db: deps.db.clone(),
            clock: Arc::clone(&deps.clock),
            store: Arc::clone(&deps.store),
            deadline: runtime.config().request_deadline,
            runtime: Some(runtime),
            queue: true,
        }
    }

    /// Operations through `runtime` in the only process that holds documents (a plugin that is a
    /// program of its own). Nothing goes through the queue, so no request lies in the database: a
    /// program that is paused writes nothing, and an erasure leaves no names there. While
    /// `runtime` does not lead, a call waits two seconds and is then [`OpError::Unavailable`].
    #[must_use]
    pub fn in_process(runtime: CollabRuntime) -> Self {
        Self {
            queue: false,
            ..Self::with_runtime(runtime)
        }
    }

    /// Operations from a process that runs no collaboration runtime (a worker): always through
    /// the queue.
    #[must_use]
    pub fn queue_only(
        db: Db,
        clock: Arc<dyn Clock>,
        store: Arc<dyn CollabStore>,
        deadline: Duration,
    ) -> Self {
        Self {
            db,
            clock,
            store,
            runtime: None,
            queue: true,
            deadline,
        }
    }

    /// Runs `request` on `doc` for `caller`; the result is the handler's JSON value.
    ///
    /// # Errors
    /// [`OpError`]. After [`OpError::Unavailable`] the caller may ask again at once.
    pub async fn call(
        &self,
        doc: DocId,
        request: DocRequest,
        caller: &Caller,
    ) -> Result<Value, OpError> {
        if let Some(runtime) = self.runtime.as_ref().filter(|_| !self.queue) {
            let mut state = runtime.watch();
            let leads = state.wait_for(|now| *now != LeaderState::Standby);
            let leads = tokio::time::timeout(STARTING, leads).await;
            if !matches!(leads, Ok(Ok(_))) {
                return Err(OpError::Unavailable);
            }
        }
        if let Some(runtime) = &self.runtime
            && runtime.is_leader()
        {
            match runtime.registry().open(doc).await {
                Ok(handle) => {
                    return handle
                        .exec(request, caller.clone(), None)
                        .await
                        .map_err(OpError::for_caller);
                }
                Err(OpenError::NotFound) => return Err(OpError::NotFound),
                Err(OpenError::Capacity | OpenError::Unavailable) => {
                    return Err(OpError::Unavailable);
                }
                // Leadership ended in between: use the queue.
                Err(OpenError::NotLeader) => {}
            }
        }
        if !self.queue {
            return Err(OpError::Unavailable);
        }
        self.call_queued(doc, request, caller).await
    }

    fn system(&self) -> Ctx {
        Ctx::system(
            format!("{}.docops", self.store.schema()),
            Arc::clone(&self.clock),
        )
    }

    async fn call_queued(
        &self,
        doc: DocId,
        request: DocRequest,
        caller: &Caller,
    ) -> Result<Value, OpError> {
        let unavailable = |error: &dyn std::fmt::Display| {
            tracing::warn!(%error, "a document request cannot be queued");
            OpError::Unavailable
        };
        let id = Uuid::now_v7();
        let caller_json = caller.to_json().map_err(|e| OpError::Refused {
            message: e.to_string(),
        })?;
        let mut tx = Tx::begin(&self.db, self.store.schema(), &self.system())
            .await
            .map_err(|e| unavailable(&e))?;
        let queued = self
            .store
            .enqueue_request(
                &mut tx,
                &NewRequest {
                    id,
                    doc,
                    kind: request.kind,
                    body: request.body,
                    caller: caller_json,
                    deadline_secs: self.deadline.as_secs_f64(),
                },
            )
            .await;
        let remaining = match queued {
            Ok(remaining) => remaining,
            Err(error) => {
                let _ = tx.rollback().await;
                return Err(unavailable(&error));
            }
        };
        tx.commit().await.map_err(|e| unavailable(&e))?;

        let give_up = tokio::time::Instant::now()
            + Duration::from_secs_f64(remaining.max(0.0))
            + Duration::from_secs(1);
        let mut pause = Duration::from_millis(20);
        loop {
            if let Some(result) = self.read_result(id).await? {
                return interpret(&result);
            }
            if tokio::time::Instant::now() >= give_up {
                break;
            }
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(Duration::from_millis(250));
        }
        // Abandon: winning means the leader can never apply it.
        match self.abandon(id).await {
            Ok(true) => Err(OpError::Unavailable),
            // The leader wrote its result first (or the update could not run: read it again).
            Ok(false) | Err(_) => match self.read_result(id).await? {
                Some(result) => interpret(&result),
                None => Err(OpError::Unavailable),
            },
        }
    }

    /// Gives up on request `id`; true when this call won.
    async fn abandon(&self, id: Uuid) -> Result<bool, CollabError> {
        let mut tx = Tx::begin(&self.db, self.store.schema(), &self.system()).await?;
        match self.store.abandon_request(&mut tx, id).await {
            Ok(won) => {
                tx.commit().await?;
                Ok(won)
            }
            Err(error) => {
                let _ = tx.rollback().await;
                Err(error)
            }
        }
    }

    async fn read_result(&self, id: Uuid) -> Result<Option<Value>, OpError> {
        let unavailable = |error: &dyn std::fmt::Display| {
            tracing::warn!(%error, "a document request's result cannot be read");
            OpError::Unavailable
        };
        let mut tx = Tx::begin(&self.db, self.store.schema(), &self.system())
            .await
            .map_err(|e| unavailable(&e))?;
        let result = self.store.request_result(&mut tx, id).await;
        let _ = tx.rollback().await;
        result.map_err(|e| unavailable(&e))
    }
}

pub(crate) fn interpret(result: &Value) -> Result<Value, OpError> {
    if let Some(ok) = result.get("ok") {
        return Ok(ok.clone());
    }
    if result.get("abandoned").is_some() {
        return Err(OpError::Unavailable);
    }
    match serde_json::from_value::<OpError>(result.clone()) {
        Ok(error) => Err(error.for_caller()),
        Err(_) => Err(OpError::Unavailable),
    }
}

/// Deletes request rows older than `older_than` (the module's housekeeping job, plan D10: 24 h).
///
/// # Errors
/// The database's error.
pub async fn purge_requests(
    db: &Db,
    store: &dyn CollabStore,
    clock: &Arc<dyn Clock>,
    older_than: Duration,
) -> Result<u64, CollabError> {
    let cx = Ctx::system(
        format!("{}.housekeeping", store.schema()),
        Arc::clone(clock),
    );
    let mut tx = Tx::begin(db, store.schema(), &cx).await?;
    match store.purge_requests(&mut tx, older_than).await {
        Ok(purged) => {
            tx.commit().await?;
            Ok(purged)
        }
        Err(error) => {
            let _ = tx.rollback().await;
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn requests_and_errors_round_trip() {
        let request = DocRequest::new("apply", json!({"ops": [1, 2], "base": 3}));
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(serde_json::from_value::<DocRequest>(json).unwrap(), request);
        for error in [
            OpError::Unavailable,
            OpError::NotFound,
            OpError::Forbidden,
            OpError::Disabled,
            OpError::Refused {
                message: "no".into(),
            },
            OpError::Rejected {
                reason: "stale".into(),
                message: "the proposal is stale".into(),
                current: json!({"doc_version": 4}),
            },
        ] {
            let back: OpError =
                serde_json::from_value(serde_json::to_value(&error).unwrap()).unwrap();
            assert_eq!(back, error);
        }
    }

    #[test]
    fn a_stored_result_is_read_back_as_the_caller_sees_it() {
        assert_eq!(interpret(&json!({"ok": 1})).unwrap(), json!(1));
        assert_eq!(
            interpret(&json!({"abandoned": true})).unwrap_err(),
            OpError::Unavailable
        );
        assert_eq!(
            interpret(&json!({"code": "forbidden"})).unwrap_err(),
            OpError::Forbidden
        );
        // What the Notes ledger and a module's own refusals look like stays readable.
        assert_eq!(
            interpret(&json!({"code": "refused", "message": "no"})).unwrap_err(),
            OpError::Refused {
                message: "no".into()
            }
        );
        // An unknown code is never mistaken for success.
        assert_eq!(
            interpret(&json!({"code": "from_the_future"})).unwrap_err(),
            OpError::Unavailable
        );
    }

    #[test]
    fn uncertain_and_abandoned_requests_are_unavailable_to_callers() {
        assert_eq!(OpError::Uncertain.for_caller(), OpError::Unavailable);
        assert_eq!(OpError::Abandoned.for_caller(), OpError::Unavailable);
        assert_eq!(OpError::Forbidden.for_caller(), OpError::Forbidden);
    }

    #[test]
    fn authorization_and_store_errors_map_to_operation_errors() {
        assert_eq!(OpError::from(AuthzError::NotFound), OpError::NotFound);
        assert_eq!(OpError::from(AuthzError::Disabled), OpError::Disabled);
        assert_eq!(OpError::from(AuthzError::Forbidden), OpError::Forbidden);
        assert_eq!(OpError::from(AuthzError::Unavailable), OpError::Unavailable);
        assert_eq!(OpError::from(CollabError::DocGone), OpError::NotFound);
        assert_eq!(
            OpError::from(CollabError::Db("x".into())),
            OpError::Unavailable
        );
    }
}
