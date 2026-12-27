//! Server-side operations on a live document from any process (plan D10, ADR-0032 Decision 4
//! as replaced).
//!
//! # The request framework
//!
//! An operation is a variant of [`DocRequest`] that runs **inside the document's actor on the
//! leader**, with the live document at hand, after everything clients wrote has been saved. The
//! caller is a [`Caller`]: the actor and the (serialized) principal on whose behalf it runs.
//!
//! * In the leader process [`DocOps::call`] sends the request to the actor's mailbox.
//! * Elsewhere (a worker's reconciler, a standby replica) it inserts a `notes.doc_request` row
//!   (deadline = database `now()` plus [`CollabConfig::request_deadline`](super::CollabConfig))
//!   and `pg_notify('notes_doc_request', id)` in one transaction, and polls the row. The
//!   leader's dispatcher (`requests.rs`) listens, polls every second, and hands the request to
//!   the actor. Its write transaction locks the request row (`result IS NULL AND deadline >
//!   now()`), writes the effect and the `result` together, commits, and notifies
//!   `notes_doc_reply`.
//! * The caller waits until the deadline plus one second, then abandons with
//!   `UPDATE … SET result = '{"abandoned":true}' WHERE id = $1 AND result IS NULL`. Winning
//!   means nothing was or will be applied (the leader's row lock fails afterwards); losing means
//!   the result is there. That is the exactly-once fence for abandoned calls.
//! * An uncertain commit retires the actor and writes no result; the caller abandons or times out.
//!
//! # Adding an operation (Groups F and H)
//!
//! 1. Add a variant to [`DocRequest`] (serde-tagged by `op`) and map it to one of the allowed
//!    `doc_request.kind` values in [`DocRequest::kind`].
//! 2. Add an `async fn` taking `&mut OpCx` and a match arm in [`execute`].
//! 3. In it: `let mut tx = cx.begin(Need::…).await?;` (epoch fence, the document's write
//!    barrier, the request row's claim and the caller's re-authorization with the note locked,
//!    all in that transaction), do the writes through `&mut **tx`, call
//!    `cx.record_result(&mut tx, &value)` and finish with `cx.commit(tx).await?`. Apply the
//!    committed update to the live document only after `commit` returned `Ok`.
//!
//! Document contents are never logged.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::principal::{
    AgentScope, DataClass, Principal, PrincipalKind, ProjectSet, Role, ScopeSet,
};
use wrapt_core::time::Clock;
use wrapt_db::{Db, Tx};
use wrapt_doc_format::{Op, OpProblem, project, yjs};
use yrs::Doc;

mod apply;

pub(crate) use apply::handler::before_markdown;

use super::access::{self, Verdict};
use super::actor::Shared;
use super::config::{CommitFault, CommitSite};
use super::leader::{CollabRuntime, FencedTx};
use super::registry::{OpenError, OpenPurpose};
use crate::roles::Need;
use crate::{ENABLED, SCHEMA};

/// Who asks: the actor of the request and the principal whose rights apply.
///
/// The principal travels through the `doc_request` row as JSON, an agent's grant scope
/// (toolsets, write policies, resource limit, sandbox, expiry) included, so the leader re-runs
/// the same authorization the caller's process would. The row is written and read only by this
/// module; the leader re-checks the caller's role and the note's access in its own transaction.
#[derive(Debug, Clone)]
pub struct Caller {
    actor: Actor,
    principal: Principal,
}

#[derive(Serialize, Deserialize)]
struct CallerWire {
    actor: Actor,
    user_id: UserId,
    role: Role,
    kind: PrincipalKind,
    principal_ids: Vec<Uuid>,
    data_classes: Vec<DataClass>,
    scopes: Option<ScopeSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent: Option<AgentScope>,
    /// The projects the caller reaches (ADR-0112); absent means isolation was off (`Unscoped`),
    /// which is also how a row written before projects reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    projects: Option<ProjectsWire>,
    /// The `(module, project)` pairs switched off for the caller.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    modules_off: Vec<(String, Uuid)>,
}

/// [`ProjectSet`](wrapt_core::principal::ProjectSet) on the wire of a queued request.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ProjectsWire {
    All,
    List(Vec<Uuid>),
}

impl Caller {
    /// A caller.
    #[must_use]
    pub fn new(actor: Actor, principal: Principal) -> Self {
        Self { actor, principal }
    }

    /// The actor.
    #[must_use]
    pub fn actor(&self) -> &Actor {
        &self.actor
    }

    /// The principal.
    #[must_use]
    pub fn principal(&self) -> &Principal {
        &self.principal
    }

    /// The JSON stored in `doc_request.caller`.
    ///
    /// # Errors
    /// [`OpError::Refused`] when the caller cannot be serialized.
    pub fn to_json(&self) -> Result<Value, OpError> {
        let wire = CallerWire {
            actor: self.actor.clone(),
            user_id: self.principal.user_id,
            role: self.principal.role,
            kind: self.principal.kind,
            principal_ids: self.principal.principal_ids.clone(),
            data_classes: self.principal.data_classes.iter().collect(),
            scopes: self.principal.scopes.clone(),
            agent: self.principal.agent.clone(),
            projects: match &self.principal.projects {
                ProjectSet::Unscoped => None,
                ProjectSet::All => Some(ProjectsWire::All),
                ProjectSet::List(ids) => Some(ProjectsWire::List(ids.clone())),
            },
            modules_off: self
                .principal
                .modules_off
                .iter()
                .map(|o| (o.module.clone(), o.project))
                .collect(),
        };
        serde_json::to_value(wire).map_err(|e| OpError::Refused {
            message: e.to_string(),
        })
    }

    /// Reads the JSON of `doc_request.caller`.
    #[must_use]
    pub fn from_json(value: &Value) -> Option<Self> {
        let wire: CallerWire = serde_json::from_value(value.clone()).ok()?;
        let mut principal = Principal::new(wire.user_id, wire.role, wire.kind);
        principal.principal_ids = wire.principal_ids;
        principal.data_classes = wire.data_classes.into_iter().collect();
        principal.scopes = wire.scopes;
        principal.agent = wire.agent;
        principal.projects = match wire.projects {
            None => ProjectSet::Unscoped,
            Some(ProjectsWire::All) => ProjectSet::All,
            Some(ProjectsWire::List(ids)) => ProjectSet::list(ids),
        };
        principal = principal.with_modules_off(
            wire.modules_off
                .into_iter()
                .map(|(module, project)| wrapt_core::principal::ModuleOff { module, project }),
        );
        Some(Self {
            actor: wire.actor,
            principal,
        })
    }
}

/// A server operation (see the module documentation for how to add one).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
#[non_exhaustive]
pub enum DocRequest {
    /// Saves pending changes, projects the live document and returns
    /// `{"doc_version": n, "markdown": "…"}`.
    RenderLive,
    /// Applies Markdown operations (`:edit`, plan D13) as the caller. A person or an agent that
    /// the policies allow to write directly.
    ApplyOps {
        /// The operations, at most 20, applied atomically in order.
        ops: Vec<Op>,
        /// The `doc_version` the caller read; the base of `replace_all` and of id hints.
        #[serde(default)]
        base_version: Option<i64>,
        /// A repeat for the same page and agent source returns the first outcome.
        #[serde(default)]
        idempotency_key: Option<String>,
        /// Why the edit is made (kept with the record, never in events).
        #[serde(default)]
        reason: Option<String>,
    },
    /// Applies MCP edit arguments and records replay in the same fenced transaction.
    ToolEdit {
        /// The complete original tool arguments, including the idempotency key.
        args: Value,
    },
    /// Reverts an edit for its source with an atomic MCP request ledger.
    ToolRevert {
        /// The complete original tool arguments.
        args: Value,
    },
    /// Appends a `childPage` block for the page `child` (`N-n`) at the end of the document, unless
    /// the document has one for it already (plan H5). Returns `{"appended": bool}`.
    AppendChildPage {
        /// The child page's key.
        child: String,
    },
    /// Runs `ops` on a fork of the live document and writes nothing (the `notes.edit` handler's
    /// `validate` and `render_diff`, plan D14). Returns `{"resolved": true, "doc_version",
    /// "before_md", "after_md"}`, or `{"resolved": false, "doc_version", "outline"}` when an
    /// operation no longer resolves.
    ValidateOps {
        /// The operations, at most 20.
        ops: Vec<Op>,
        /// The `doc_version` the proposer read.
        #[serde(default)]
        base_version: Option<i64>,
        /// Whether the caller must be able to write (validation) or only read (a diff).
        write: bool,
    },
    /// The `notes.edit` handler's apply (plan D14): the ledger row first, then the caller's
    /// write access, then the operations as the proposer's edit with the caller (the approver)
    /// as the transaction's actor. Returns the recorded `Applied`.
    HandlerApply {
        /// The proposal.
        proposal: Uuid,
        /// The attempt generation, checked against the ledger's fence.
        attempt: i64,
        /// Who proposed the edit: the agent the record is attributed to.
        proposer: Actor,
        /// The accountable user of the proposer.
        accountable: Uuid,
        /// The operations.
        ops: Vec<Op>,
        /// The `doc_version` the proposer read.
        #[serde(default)]
        base_version: Option<i64>,
        /// The proposer's reason, kept with the record.
        #[serde(default)]
        reason: Option<String>,
        /// The proposal's key (`PC-n`), kept with the record so the edit list and the REST
        /// revert can name it (Notes cannot look a key up from the id).
        #[serde(default)]
        proposal_key: Option<String>,
    },
    /// The `notes.edit` handler's revert (plan D14): all-or-nothing revert of the recorded edit
    /// `edit` (`None`: the apply changed nothing). Returns the recorded `Reverted`.
    HandlerRevert {
        /// The proposal.
        proposal: Uuid,
        /// The attempt generation, checked against the ledger's fence.
        attempt: i64,
        /// The `notes.agent_edit` the apply recorded.
        #[serde(default)]
        edit: Option<Uuid>,
    },
    /// The REST revert (plan D15, H4): reverts the recorded agent edit `edit` of this note as the
    /// caller, who must be able to write it. Blocks people changed since are listed and kept
    /// (`RevertMode::Partial`). Returns `{"doc_version", "reverted", "conflicts"}`; an edit that
    /// came through a proposal or was reverted already is [`OpError::Refused`].
    RevertEdit {
        /// The `notes.agent_edit` to revert.
        edit: Uuid,
    },
    /// Test only (needs the test hooks): a write that records nothing but the request's result.
    #[doc(hidden)]
    NoopWrite {
        /// Echoed in the result.
        tag: String,
    },
}

impl DocRequest {
    /// The `doc_request.kind` this request is stored under.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::RenderLive => "render_live",
            Self::ApplyOps { .. } | Self::ToolEdit { .. } => "apply_ops",
            Self::ToolRevert { .. } => "revert_edit",
            Self::AppendChildPage { .. } => "append_child_page",
            Self::ValidateOps { .. } => "validate_ops",
            Self::HandlerApply { .. } => "handler_apply",
            Self::HandlerRevert { .. } => "handler_revert",
            Self::RevertEdit { .. } => "revert_edit",
            // The kind column's check lists the operations Groups F and H add; the test-only
            // operation borrows `handler_apply`. The body's `op` is what the leader dispatches on.
            Self::NoopWrite { .. } => "handler_apply",
        }
    }
}

/// Why an operation did not complete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum OpError {
    /// No leader answered in time, or the actor ended: nothing was applied; retry later.
    #[error("the collaboration leader is unavailable")]
    Unavailable,
    /// The note does not exist or the caller cannot read it.
    #[error("the note does not exist or cannot be read")]
    NotFound,
    /// The caller may read the note but not do this to it.
    #[error("the caller may not do this to the note")]
    Forbidden,
    /// The Notes module is turned off.
    #[error("the Notes module is turned off")]
    Disabled,
    /// The operation refused for its own reason.
    #[error("refused: {message}")]
    Refused {
        /// What was wrong.
        message: String,
    },
    /// Operations of an `:edit` call cannot be applied; nothing was.
    #[error("{} operation(s) cannot be applied", .problems.len())]
    Ops {
        /// What is wrong with which operation.
        problems: Vec<OpProblem>,
    },
    /// The operations of a proposal no longer resolve; nothing was applied. `current` holds the
    /// document version and outline (the handler's `Stale`).
    #[error("the proposal is stale")]
    Stale {
        /// `{doc_version, outline}`.
        current: Value,
    },
    /// Blocks changed since the edit, so it is not reverted. `current` is `{conflicts: […]}`.
    #[error("the revert conflicts with later changes")]
    Conflict {
        /// `{conflicts: [{block_id, markdown}]}`.
        current: Value,
    },
    /// The ledger's fence refuses this attempt; nothing was applied.
    #[error("the attempt was fenced")]
    Fenced,
    /// A tool key already names a different request.
    #[error("the idempotency key was used for another request")]
    IdempotencyKeyReused,
    /// The agent source made too many edit operations in the last minute.
    #[error("too many edit operations; retry later")]
    RateLimited,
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

/// What an operation works with, inside the actor.
pub(crate) struct OpCx {
    note: Uuid,
    doc: Doc,
    doc_seq: i64,
    shared: Arc<Shared>,
    row: Option<Uuid>,
    caller: Caller,
    retire: bool,
    /// Whether people edited in the last 60 s, when the actor knows (`None`: ask the database).
    people_active: Option<bool>,
    /// What to do to the live document and its sessions once the operation committed.
    effects: Vec<LiveEffect>,
}

/// A change to the live document that is applied only after its transaction committed.
#[derive(Debug)]
pub(crate) enum LiveEffect {
    /// A committed update to apply to the live document and relay to every session (it is
    /// already saved, so it is not buffered for a flush).
    Update(Vec<u8>),
    /// A synthetic awareness state shown for a short time (`json` is the state, `client` its id).
    Awareness {
        client: u64,
        json: String,
        lifetime: Duration,
    },
}

impl OpCx {
    pub(crate) fn new(
        note: Uuid,
        doc: Doc,
        doc_seq: i64,
        shared: Arc<Shared>,
        row: Option<Uuid>,
        caller: Caller,
    ) -> Self {
        Self {
            note,
            doc,
            doc_seq,
            shared,
            row,
            caller,
            retire: false,
            people_active: None,
            effects: Vec::new(),
        }
    }

    pub(crate) fn with_people_active(mut self, active: Option<bool>) -> Self {
        self.people_active = active;
        self
    }

    pub(crate) fn take_effects(&mut self) -> Vec<LiveEffect> {
        std::mem::take(&mut self.effects)
    }

    pub(crate) fn doc_seq(&self) -> i64 {
        self.doc_seq
    }

    pub(crate) fn retire_requested(&self) -> bool {
        self.retire
    }

    /// Begins the operation's write transaction (see the module documentation).
    pub(crate) async fn begin(&self, need: Need) -> Result<FencedTx, OpError> {
        self.begin_inner(Some(need), false).await
    }

    /// [`begin`](Self::begin) for a transaction whose actor is the caller's, so the events it
    /// emits name the person or the agent.
    pub(crate) async fn begin_as_caller(&self, need: Need) -> Result<FencedTx, OpError> {
        self.begin_inner(Some(need), true).await
    }

    /// [`begin_as_caller`](Self::begin_as_caller) without the caller's authorization: the epoch
    /// fence, the document's write barrier and the request's claim hold, and the caller still has
    /// to pass [`authorize`](Self::authorize). The `ApplyHandler` needs the gap: a recorded result
    /// is returned before any authorization or fence check (guide section 5, obligation 1).
    pub(crate) async fn begin_unauthorized(&self) -> Result<FencedTx, OpError> {
        self.begin_inner(None, true).await
    }

    async fn begin_inner(&self, need: Option<Need>, as_caller: bool) -> Result<FencedTx, OpError> {
        if self.row.is_some()
            && let Some(hooks) = &self.shared.config.hooks
        {
            hooks.before_request_lock(self.note).await;
        }
        let begun = if as_caller {
            let clock = Arc::clone(self.shared.fence.clock());
            let cx = Ctx::builder(
                self.caller.actor().clone(),
                self.caller.principal().clone(),
                clock,
            )
            .build()
            .map_err(|error| {
                tracing::warn!(note = %self.note, %error, "an operation's context cannot be built");
                OpError::Unavailable
            })?;
            self.shared.fence.begin_as(&cx).await
        } else {
            self.shared.fence.begin().await
        };
        let mut tx = begun.map_err(|error| {
            tracing::warn!(note = %self.note, %error, "an operation cannot begin");
            OpError::Unavailable
        })?;
        if self.caller.principal().is_system() {
            // The leader serves a system caller's request (a privacy rewrite) under a purge
            // fence too (ADR-0115).
            if let Err(error) = crate::fence::exempt(&mut tx).await {
                tracing::warn!(note = %self.note, %error, "an operation cannot begin");
                let _ = tx.rollback().await;
                return Err(OpError::Unavailable);
            }
        }
        let checked = match self.claim(&mut tx).await {
            Ok(()) => match need {
                Some(need) => self.authorize(&mut tx, need).await,
                None => Ok(()),
            },
            Err(error) => Err(error),
        };
        match checked {
            Ok(()) => Ok(tx),
            Err(error) => {
                let _ = tx.rollback().await;
                Err(error)
            }
        }
    }

    /// The document's write barrier and the request row's claim.
    async fn claim(&self, tx: &mut FencedTx) -> Result<(), OpError> {
        let unavailable = |error: sqlx::Error| {
            tracing::warn!(note = %self.note, %error, "an operation's check failed");
            OpError::Unavailable
        };
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('notes.doc:' || $1, 0))")
            .bind(self.note.to_string())
            .execute(&mut ***tx)
            .await
            .map_err(unavailable)?;
        if let Some(row) = self.row {
            let claimed: Option<i32> = sqlx::query_scalar(
                "SELECT 1 FROM notes.doc_request
                 WHERE id = $1 AND result IS NULL AND deadline > now() FOR UPDATE",
            )
            .bind(row)
            .fetch_optional(&mut ***tx)
            .await
            .map_err(unavailable)?;
            if claimed.is_none() {
                return Err(OpError::Abandoned);
            }
        }
        Ok(())
    }

    /// Locks the note with the caller's access predicate and checks what `need` asks for.
    pub(crate) async fn authorize(&self, tx: &mut FencedTx, need: Need) -> Result<(), OpError> {
        let principal = self.caller.principal();
        let mut verdicts = access::verdicts(tx, principal, &[self.note], true)
            .await
            .map_err(|_| OpError::Unavailable)?;
        access::refine_archived(&*self.shared.deps.directory, principal, &mut verdicts)
            .await
            .map_err(|_| OpError::Unavailable)?;
        let Some(Verdict::Open(access)) = verdicts.get(&self.note) else {
            return Err(OpError::NotFound);
        };
        if need == Need::Read {
            return Ok(());
        }
        if !self.shared.deps.settings.is_on(&ENABLED, principal) {
            return Err(OpError::Disabled);
        }
        if !access.may_write {
            return Err(OpError::Forbidden);
        }
        Ok(())
    }

    /// Writes the request's result in `tx` (nothing when the request came through the mailbox)
    /// and queues the reply notification.
    pub(crate) async fn record_result(
        &self,
        tx: &mut FencedTx,
        value: &Value,
    ) -> Result<(), OpError> {
        let Some(row) = self.row else {
            return Ok(());
        };
        write_result(tx, row, &json!({ "ok": value }))
            .await
            .map_err(|error| {
                tracing::warn!(note = %self.note, %error, "a result cannot be recorded");
                OpError::Unavailable
            })
    }

    /// Commits `tx`. A failure of `COMMIT` leaves the outcome unknown: the actor retires and
    /// the error is [`OpError::Uncertain`].
    pub(crate) async fn commit(&mut self, tx: FencedTx) -> Result<(), OpError> {
        let mut fault = CommitFault::None;
        if let Some(hooks) = &self.shared.config.hooks {
            hooks.before_commit(CommitSite::Operation, self.note).await;
            fault = hooks.commit_fault(CommitSite::Operation, self.note);
        }
        if fault == CommitFault::FailBeforeCommit {
            let _ = tx.rollback().await;
            return Err(OpError::Unavailable);
        }
        match tx.commit().await {
            Ok(()) if fault == CommitFault::FailAfterCommit => {
                self.retire = true;
                Err(OpError::Uncertain)
            }
            Ok(()) => Ok(()),
            Err(error) => {
                tracing::warn!(note = %self.note, %error, "an operation's commit failed; the outcome is unknown");
                self.retire = true;
                Err(OpError::Uncertain)
            }
        }
    }
}

/// `UPDATE … SET result` for a request row that has none yet, and the reply notification.
pub(crate) async fn write_result(
    tx: &mut FencedTx,
    row: Uuid,
    result: &Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE notes.doc_request SET result = $2, finished_at = now()
         WHERE id = $1 AND result IS NULL",
    )
    .bind(row)
    .bind(result)
    .execute(&mut ***tx)
    .await?;
    sqlx::query("SELECT pg_notify('notes_doc_reply', $1)")
        .bind(row.to_string())
        .execute(&mut ***tx)
        .await?;
    Ok(())
}

/// Runs `request` in the actor.
pub(crate) async fn execute(cx: &mut OpCx, request: DocRequest) -> Result<Value, OpError> {
    match request {
        DocRequest::RenderLive => render_live(cx).await,
        DocRequest::ApplyOps {
            ops,
            base_version,
            idempotency_key,
            reason,
        } => {
            apply::apply_ops(
                cx,
                apply::ApplyArgs {
                    ops,
                    base_version,
                    idempotency_key,
                    reason,
                    proposal: None,
                    proposal_key: None,
                },
            )
            .await
        }
        DocRequest::ToolEdit { args } => apply::tool_edit(cx, args).await,
        DocRequest::ToolRevert { args } => apply::handler::tool_revert(cx, args).await,
        DocRequest::AppendChildPage { child } => apply::append_child_page(cx, &child).await,
        DocRequest::ValidateOps {
            ops,
            base_version,
            write,
        } => apply::handler::validate_ops(cx, ops, base_version, write).await,
        DocRequest::HandlerApply {
            proposal,
            attempt,
            proposer,
            accountable,
            ops,
            base_version,
            reason,
            proposal_key,
        } => {
            apply::handler::handler_apply(
                cx,
                apply::handler::HandlerApply {
                    proposal,
                    attempt,
                    proposer,
                    accountable,
                    ops,
                    base_version,
                    reason,
                    proposal_key,
                },
            )
            .await
        }
        DocRequest::HandlerRevert {
            proposal,
            attempt,
            edit,
        } => apply::handler::handler_revert(cx, proposal, attempt, edit).await,
        DocRequest::RevertEdit { edit } => apply::handler::rest_revert(cx, edit).await,
        DocRequest::NoopWrite { tag } => noop_write(cx, &tag).await,
    }
}

async fn noop_write(cx: &mut OpCx, tag: &str) -> Result<Value, OpError> {
    if cx.shared.config.hooks.is_none() {
        return Err(OpError::Refused {
            message: "this operation exists for tests".to_owned(),
        });
    }
    let mut tx = cx.begin(Need::Write).await?;
    let value = json!({ "noop": tag });
    cx.record_result(&mut tx, &value).await?;
    cx.commit(tx).await?;
    Ok(value)
}

async fn render_live(cx: &mut OpCx) -> Result<Value, OpError> {
    let mut tx = cx.begin(Need::Read).await?;
    let unavailable = |error: sqlx::Error| {
        tracing::warn!(%error, "the live render failed");
        OpError::Unavailable
    };
    let seq = cx.doc_seq;
    let current: Option<(i64, String)> = sqlx::query_as(
        "SELECT doc_seq, markdown FROM notes.projection WHERE note_id = $1 FOR UPDATE",
    )
    .bind(cx.note)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let (doc_version, markdown) = match current {
        // Already projected at this state (or a later one): nothing to write.
        Some((projected, markdown)) if projected >= seq => (projected, markdown),
        _ => {
            let projection = project(&yjs::read_doc(&cx.doc));
            let now = cx.shared.fence.clock().now();
            crate::projection::publish_projected(&mut tx, cx.note, seq, &projection, now)
                .await
                .map_err(unavailable)?;
            (seq, projection.markdown)
        }
    };
    let value = json!({ "doc_version": doc_version, "markdown": markdown });
    cx.record_result(&mut tx, &value).await?;
    cx.commit(tx).await?;
    Ok(value)
}

/// The caller's side of server operations (plan D10): the mailbox in the leader process, the
/// `doc_request` queue everywhere else.
#[derive(Clone)]
pub struct DocOps {
    db: Db,
    clock: Arc<dyn Clock>,
    runtime: Option<CollabRuntime>,
    deadline: Duration,
}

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
        Self {
            db: runtime.deps().db.clone(),
            clock: Arc::clone(&runtime.deps().clock),
            deadline: runtime.config().request_deadline,
            runtime: Some(runtime),
        }
    }

    /// Operations from a process that runs no collaboration runtime (a worker): always through
    /// the queue.
    #[must_use]
    pub fn queue_only(db: Db, clock: Arc<dyn Clock>, deadline: Duration) -> Self {
        Self {
            db,
            clock,
            runtime: None,
            deadline,
        }
    }

    /// Runs `request` on `note` for `caller`; the result is the operation's JSON value.
    ///
    /// # Errors
    /// [`OpError`]. [`OpError::Unavailable`] means nothing was applied.
    pub async fn call(
        &self,
        note: Uuid,
        request: DocRequest,
        caller: &Caller,
    ) -> Result<Value, OpError> {
        if let Some(runtime) = &self.runtime
            && runtime.is_leader()
        {
            let purpose = if caller.principal().is_system() {
                OpenPurpose::Maintenance
            } else {
                OpenPurpose::Editor
            };
            match runtime.registry().open_for(note, purpose).await {
                Ok(handle) => {
                    return handle
                        .exec(request, caller.clone(), None)
                        .await
                        .map_err(OpError::for_caller);
                }
                Err(OpenError::NotFound) => return Err(OpError::NotFound),
                Err(OpenError::Capacity | OpenError::Unavailable | OpenError::Disabled) => {
                    return Err(OpError::Unavailable);
                }
                // Leadership ended in between: use the queue.
                Err(OpenError::NotLeader) => {}
            }
        }
        self.call_queued(note, request, caller).await
    }

    /// `render_live`: `(doc_version, markdown)` of the live document.
    ///
    /// # Errors
    /// [`OpError`].
    pub async fn render_live(&self, note: Uuid, caller: &Caller) -> Result<(i64, String), OpError> {
        let value = self.call(note, DocRequest::RenderLive, caller).await?;
        let version = value.get("doc_version").and_then(Value::as_i64);
        let markdown = value.get("markdown").and_then(Value::as_str);
        match (version, markdown) {
            (Some(v), Some(m)) => Ok((v, m.to_owned())),
            _ => Err(OpError::Unavailable),
        }
    }

    async fn call_queued(
        &self,
        note: Uuid,
        request: DocRequest,
        caller: &Caller,
    ) -> Result<Value, OpError> {
        let unavailable = |error: &dyn std::fmt::Display| {
            tracing::warn!(%error, "a document request cannot be queued");
            OpError::Unavailable
        };
        let id = Uuid::now_v7();
        let body = serde_json::to_value(&request).map_err(|e| unavailable(&e))?;
        let caller_json = caller.to_json()?;
        let cx = Ctx::system("notes.docops", Arc::clone(&self.clock));
        let mut tx = Tx::begin(&self.db, SCHEMA, &cx)
            .await
            .map_err(|e| unavailable(&e))?;
        if caller.principal().is_system() {
            // A system caller is privacy maintenance (an erasure rewrite): it queues under a
            // purge fence too (ADR-0115).
            crate::fence::exempt(&mut tx)
                .await
                .map_err(|e| unavailable(&e))?;
        }
        let remaining: f64 = sqlx::query_scalar(
            "INSERT INTO notes.doc_request (id, note_id, kind, body, caller, created_at, deadline)
             VALUES ($1, $2, $3, $4, $5, now(), now() + make_interval(secs => $6))
             RETURNING EXTRACT(EPOCH FROM (deadline - now()))::float8",
        )
        .bind(id)
        .bind(note)
        .bind(request.kind())
        .bind(&body)
        .bind(&caller_json)
        .bind(self.deadline.as_secs_f64())
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| unavailable(&e))?;
        sqlx::query("SELECT pg_notify('notes_doc_request', $1)")
            .bind(id.to_string())
            .execute(&mut *tx)
            .await
            .map_err(|e| unavailable(&e))?;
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
        // Abandon: winning the update means the leader can never apply it.
        match self.abandon(id, caller.principal().is_system()).await {
            Ok(true) => Err(OpError::Unavailable),
            // The leader wrote its result first (or the update could not run: read it again).
            Ok(false) | Err(_) => match self.read_result(id).await? {
                Some(result) => interpret(&result),
                None => Err(OpError::Unavailable),
            },
        }
    }

    fn system(&self) -> Ctx {
        Ctx::system("notes.docops", Arc::clone(&self.clock))
    }

    /// `UPDATE … SET result = '{"abandoned":true}' WHERE id = $1 AND result IS NULL`; true when
    /// this call won.
    async fn abandon(&self, id: Uuid, exempt: bool) -> Result<bool, wrapt_db::DbError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.system()).await?;
        if exempt {
            crate::fence::exempt(&mut tx).await?;
        }
        let done = sqlx::query(
            "UPDATE notes.doc_request SET result = '{\"abandoned\":true}'::jsonb, finished_at = now()
             WHERE id = $1 AND result IS NULL",
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(wrapt_db::DbError::from)?;
        tx.commit().await?;
        Ok(done.rows_affected() == 1)
    }

    async fn read_result(&self, id: Uuid) -> Result<Option<Value>, OpError> {
        let unavailable = |error: &dyn std::fmt::Display| {
            tracing::warn!(%error, "a document request's result cannot be read");
            OpError::Unavailable
        };
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.system())
            .await
            .map_err(|e| unavailable(&e))?;
        let result = sqlx::query_scalar::<_, Option<Value>>(
            "SELECT result FROM notes.doc_request WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| unavailable(&e))?;
        let _ = tx.rollback().await;
        Ok(result.flatten())
    }
}

fn interpret(result: &Value) -> Result<Value, OpError> {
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

/// Deletes request rows older than `older_than` (the `notes.housekeeping` job, plan D10: 24 h).
///
/// # Errors
/// The database's error.
pub async fn purge_requests(
    db: &Db,
    clock: &Arc<dyn Clock>,
    older_than: Duration,
) -> Result<u64, wrapt_db::DbError> {
    let cx = Ctx::system("notes.housekeeping", Arc::clone(clock));
    let mut tx = Tx::begin(db, SCHEMA, &cx).await?;
    crate::fence::exempt(&mut tx).await?;
    let done = sqlx::query(
        "DELETE FROM notes.doc_request WHERE created_at < now() - make_interval(secs => $1)",
    )
    .bind(older_than.as_secs_f64())
    .execute(&mut *tx)
    .await
    .map_err(wrapt_db::DbError::from)?;
    let tools = sqlx::query(
        "DELETE FROM notes.tool_request WHERE created_at < now() - make_interval(secs => $1)",
    )
    .bind(older_than.as_secs_f64())
    .execute(&mut *tx)
    .await
    .map_err(wrapt_db::DbError::from)?;
    tx.commit().await?;
    Ok(done.rows_affected() + tools.rows_affected())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use wrapt_core::id::UserId;

    #[test]
    fn a_caller_round_trips_through_json() {
        let user = UserId::new();
        let mut principal = Principal::new(user, Role::Member, PrincipalKind::Pat);
        principal.principal_ids.push(Uuid::now_v7());
        principal.data_classes = [DataClass::Revenue].into_iter().collect();
        let caller = Caller::new(Actor::User { user_id: user }, principal.clone());
        let back = Caller::from_json(&caller.to_json().unwrap()).unwrap();
        assert_eq!(back.principal(), &principal);
        assert_eq!(back.actor(), caller.actor());
    }

    /// A queued request carries the caller's projects and switched-off modules (ADR-0112), or a
    /// request run by another process would read as isolation off.
    #[test]
    fn a_scoped_caller_round_trips_its_projects_and_switched_off_modules() {
        use wrapt_core::principal::ModuleOff;
        let user = UserId::new();
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let off = ModuleOff {
            module: "notes".to_owned(),
            project: a,
        };
        for projects in [
            ProjectSet::list([a, b]),
            ProjectSet::All,
            ProjectSet::list([]),
        ] {
            let principal = Principal::new(user, Role::Member, PrincipalKind::Pat)
                .with_projects(projects.clone())
                .with_modules_off([off.clone()]);
            let caller = Caller::new(Actor::User { user_id: user }, principal.clone());
            let back = Caller::from_json(&caller.to_json().unwrap()).unwrap();
            assert_eq!(back.principal().projects, projects);
            assert_eq!(back.principal(), &principal);
        }
        // Isolation off writes nothing new, and a row written before projects reads as `Unscoped`.
        let open = Caller::new(
            Actor::User { user_id: user },
            Principal::new(user, Role::Member, PrincipalKind::Pat),
        );
        let json = open.to_json().unwrap();
        assert!(json.get("projects").is_none() && json.get("modules_off").is_none());
        assert_eq!(
            Caller::from_json(&json).unwrap().principal().projects,
            ProjectSet::Unscoped
        );
    }

    #[test]
    fn an_agent_caller_round_trips_with_its_grant_scope() {
        use wrapt_core::agent::{PolicyKey, PolicyMode, WritePolicies};
        use wrapt_core::id::GrantId;
        use wrapt_core::principal::{Scope, ScopeLevel};
        use wrapt_core::time::Timestamp;
        let user = UserId::new();
        let write: Scope = "notes:write".parse().unwrap();
        let mut principal = Principal::new(user, Role::Member, PrincipalKind::Agent);
        principal.scopes = Some([write, "notes:read".parse().unwrap()].into_iter().collect());
        principal.agent = Some(
            AgentScope::new(
                GrantId::new(),
                "TH-7".parse().unwrap(),
                Timestamp::from_microsecond(1_900_000_000_000_000).unwrap(),
            )
            .with_toolsets(["core"])
            .with_policies(WritePolicies::new().with(PolicyKey::Scope(write), PolicyMode::Review))
            .with_sandbox("sbx-1"),
        );
        assert!(matches!(
            write,
            Scope::Module {
                level: ScopeLevel::Write,
                ..
            }
        ));
        let caller = Caller::new(Actor::User { user_id: user }, principal.clone());
        let back = Caller::from_json(&caller.to_json().unwrap()).unwrap();
        assert_eq!(back.principal(), &principal);
    }

    #[test]
    fn requests_and_errors_round_trip() {
        for request in [
            DocRequest::RenderLive,
            DocRequest::NoopWrite { tag: "t".into() },
            DocRequest::ApplyOps {
                ops: vec![Op::Append {
                    markdown: "text".into(),
                }],
                base_version: Some(3),
                idempotency_key: Some("k".into()),
                reason: None,
            },
            DocRequest::AppendChildPage {
                child: "N-2".into(),
            },
        ] {
            let json = serde_json::to_value(&request).unwrap();
            assert_eq!(serde_json::from_value::<DocRequest>(json).unwrap(), request);
        }
        let error = OpError::Refused {
            message: "no".into(),
        };
        assert_eq!(
            serde_json::from_value::<OpError>(serde_json::to_value(&error).unwrap()).unwrap(),
            error
        );
        assert_eq!(interpret(&json!({"ok": 1})).unwrap(), json!(1));
        assert_eq!(
            interpret(&json!({"abandoned": true})).unwrap_err(),
            OpError::Unavailable
        );
        assert_eq!(
            interpret(&json!({"code": "forbidden"})).unwrap_err(),
            OpError::Forbidden
        );
    }
}
