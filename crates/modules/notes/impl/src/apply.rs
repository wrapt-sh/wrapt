//! The `notes.edit` [`ApplyHandler`] (plan D14, SV8b contract, module author guide section 5): an
//! agent's edit that the page's policy or the agent's write policy holds back is applied, and
//! reverted, when a person approves it.
//!
//! The handler runs in whatever process the shell runs in: its approvals run in a server, its
//! reconciliation in a worker. The document is changed only in the collaboration leader's actor,
//! so every call that touches the document goes through [`DocOps`]: the mailbox when this process
//! leads, the `doc_request` queue otherwise. `settle` needs no actor at all, only the ledger.
//!
//! The six obligations map to the code like this: the ledger and the fence are `crate::ledger`
//! used by the actor's `handler_apply` and `handler_revert` and by [`EditHandler::settle`];
//! certain errors come only from before the actor's `COMMIT` (anything else is `Unknown`); the
//! actor re-checks the caller's write access on every fresh call and never consults the agent
//! write policy; staleness is "the operations no longer resolve" and a revert conflicts when a
//! changed block differs from the edit's result; `settle` neither reads nor authorizes anything
//! but the ledger; and `validate`, `render_diff` and the errors carry only what the caller may
//! read.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;
use wrapt_core::actor::ActorKind;
use wrapt_core::principal::DataClass;
use wrapt_core::{Ctx, ErrorCode, Version};
use wrapt_db::Tx;
use wrapt_doc_format::BlockRecord;
use wrapt_notes_api::{AgentPolicy, EditMode, EditOp, EditRequest};
use wrapt_shell_api::{
    Applied, ApplyCall, ApplyError, ApplyHandler, Attempt, DiffDoc, Operation, PolicyFloor,
    ProposalClass, ProposalId, ProposalView, RevertCall, Reverted, SettleError, Settled, Validated,
};

use crate::collab::{Caller, CollabConfig, DocOps, DocRequest, OpError};
use crate::edit::{EDIT_KIND, engine_ops};
use crate::ledger;
use crate::page_sql::{self, Life, Loaded, Which};
use crate::pages::{effective_policy, read_role};
use crate::service::Service;
use crate::{ENABLED, NotesDeps, SCHEMA};

/// The platform handles and the document operations of the handler, bound after the platform
/// exists. The composition root fills the dependencies in every process role; a server that
/// runs the collaboration runtime also fills the operations. Without them the handler reaches
/// the leader through the request queue, which is how a worker does it.
#[derive(Clone, Default)]
pub struct LateEditHandler(Arc<LateParts>);

#[derive(Default)]
struct LateParts {
    deps: OnceLock<NotesDeps>,
    ops: OnceLock<DocOps>,
}

impl LateEditHandler {
    pub(crate) fn deps(&self) -> Option<&NotesDeps> {
        self.0.deps.get()
    }
    /// An unbound handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the platform handles; the first binding wins. Returns whether this one was installed.
    pub fn set_deps(&self, deps: NotesDeps) -> bool {
        self.0.deps.set(deps).is_ok()
    }

    /// Binds this process's document operations (its collaboration runtime); the first binding
    /// wins. Returns whether this one was installed.
    pub fn set_ops(&self, ops: DocOps) -> bool {
        self.0.ops.set(ops).is_ok()
    }
}

impl std::fmt::Debug for LateEditHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LateEditHandler")
            .field("deps", &self.0.deps.get().is_some())
            .field("ops", &self.0.ops.get().is_some())
            .finish()
    }
}

/// The `notes.edit` handler, registered before the platform exists and filled through `late`.
#[must_use]
pub fn edit_handler(late: LateEditHandler) -> Arc<dyn ApplyHandler> {
    Arc::new(EditHandler { late })
}

/// The handler over fixed dependencies and document operations (tests and embedders).
#[must_use]
pub fn edit_handler_with(deps: NotesDeps, ops: DocOps) -> Arc<dyn ApplyHandler> {
    let late = LateEditHandler::new();
    late.set_deps(deps);
    late.set_ops(ops);
    edit_handler(late)
}

struct EditHandler {
    late: LateEditHandler,
}

/// A proposal's payload (`ProposalDraft::payload` of the edit path).
#[derive(Deserialize)]
struct Payload {
    ops: Vec<EditOp>,
    #[serde(default)]
    base_version: Option<i64>,
    #[serde(default)]
    reason: Option<String>,
}

fn refused(code: ErrorCode, message: &str) -> ApplyError {
    ApplyError::Refused {
        code,
        message: message.to_owned(),
    }
}

fn unknown(error: impl std::fmt::Display) -> ApplyError {
    tracing::warn!(%error, "the notes.edit handler could not finish");
    ApplyError::Unknown(error.to_string())
}

/// An operation's failure as the handler's.
fn from_op_error(error: OpError) -> ApplyError {
    match error {
        OpError::NotFound => refused(
            ErrorCode::NotFound,
            "the page does not exist or cannot be read",
        ),
        OpError::Forbidden => refused(ErrorCode::Forbidden, "you may not edit this page"),
        OpError::Disabled => refused(ErrorCode::ServiceUnavailable, "Notes is turned off"),
        OpError::Refused { message } => refused(ErrorCode::Conflict, &message),
        OpError::Stale { current } => ApplyError::Stale { current },
        OpError::Conflict { current } => ApplyError::Conflict { current },
        OpError::Fenced => ApplyError::Fenced,
        OpError::IdempotencyKeyReused => refused(
            ErrorCode::IdempotencyKeyReused,
            "the idempotency key was used for another request",
        ),
        OpError::RateLimited => refused(
            ErrorCode::RateLimited,
            "at most 30 edit operations per minute per agent source; retry in 60 seconds",
        ),
        // Not certain, or not meant to reach a caller: the result is unknown.
        other @ (OpError::Ops { .. }
        | OpError::Unavailable
        | OpError::Abandoned
        | OpError::Uncertain) => unknown(other.for_caller()),
    }
}

fn target(view: &ProposalView) -> Result<Uuid, ApplyError> {
    view.target.as_ref().map(|t| t.id).ok_or_else(|| {
        refused(
            ErrorCode::ValidationFailed,
            "a note edit needs the page it edits",
        )
    })
}

fn no_reviewer_edits(edits: Option<&Value>) -> Result<(), ApplyError> {
    if edits.is_some() {
        return Err(refused(
            ErrorCode::ValidationFailed,
            "a note edit is approved as proposed, or rejected and proposed again",
        ));
    }
    Ok(())
}

/// The engine's operations, the base version and the reason of a proposal's payload.
type Operations = (Vec<wrapt_doc_format::Op>, Option<i64>, Option<String>);

/// The operations and base version of `view`'s payload.
fn operations(view: &ProposalView) -> Result<Operations, ApplyError> {
    let payload: Payload = serde_json::from_value(view.payload.clone()).map_err(|_| {
        refused(
            ErrorCode::ValidationFailed,
            "the proposal does not hold a note edit",
        )
    })?;
    let request = EditRequest {
        ops: payload.ops,
        mode: EditMode::Auto,
        base_version: payload.base_version,
        reason: None,
        confidence: None,
        idempotency_key: None,
    };
    let ops = engine_ops(&request).map_err(|_| {
        refused(
            ErrorCode::ValidationFailed,
            "the proposal's operations are not valid",
        )
    })?;
    Ok((ops, payload.base_version, payload.reason))
}

/// What the proposal says it would write, for a diff that cannot be computed against the page.
fn proposed_text(view: &ProposalView) -> String {
    let ops: Vec<EditOp> = view
        .payload
        .get("ops")
        .cloned()
        .and_then(|ops| serde_json::from_value(ops).ok())
        .unwrap_or_default();
    ops.iter()
        .map(|op| match op {
            EditOp::StrReplace { new, .. } => new.as_str(),
            EditOp::Insert { markdown, .. }
            | EditOp::ReplaceSection { markdown, .. }
            | EditOp::Append { markdown }
            | EditOp::ReplaceAll { markdown } => markdown.as_str(),
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn caller(cx: &Ctx) -> Caller {
    Caller::new(cx.actor().clone(), cx.principal().clone())
}

fn attempt(call: Attempt) -> i64 {
    i64::try_from(call.0).unwrap_or(i64::MAX)
}

impl EditHandler {
    fn deps(&self) -> Result<&NotesDeps, ApplyError> {
        self.late
            .0
            .deps
            .get()
            .ok_or_else(|| unknown("the notes.edit handler is not bound yet"))
    }

    fn ops(&self, deps: &NotesDeps) -> DocOps {
        self.late.0.ops.get().cloned().unwrap_or_else(|| {
            DocOps::queue_only(
                deps.db.clone(),
                Arc::clone(&deps.clock),
                CollabConfig::default().request_deadline,
            )
        })
    }

    fn enabled(deps: &NotesDeps, cx: &Ctx) -> Result<(), ApplyError> {
        if deps.settings.is_on(&ENABLED, cx.principal()) {
            Ok(())
        } else {
            Err(refused(
                ErrorCode::ServiceUnavailable,
                "Notes is turned off",
            ))
        }
    }

    /// The page when `cx` may read it.
    async fn readable(
        deps: &NotesDeps,
        cx: &Ctx,
        note: Uuid,
    ) -> Result<Option<Loaded>, ApplyError> {
        let service = Service::new(deps.clone());
        let mut tx = service.begin(cx).await.map_err(unknown)?;
        let loaded =
            page_sql::load(&mut tx, cx.principal(), Which::Id(note), Life::Live, false).await;
        let _ = tx.rollback().await;
        let loaded = loaded.map_err(|failure| unknown(format!("{failure:?}")))?;
        Ok(loaded.filter(|l| read_role(cx.principal(), l).is_ok()))
    }

    /// The recorded edit's "before" and "after" Markdown, once an apply recorded one.
    async fn recorded(
        deps: &NotesDeps,
        cx: &Ctx,
        note: Uuid,
        view: &ProposalView,
    ) -> Result<Option<(String, String)>, ApplyError> {
        let Some(edit) = view
            .applied
            .as_ref()
            .and_then(|a| a.inverse["agent_edit_id"].as_str())
            .and_then(|id| Uuid::parse_str(id).ok())
        else {
            return Ok(None);
        };
        let service = Service::new(deps.clone());
        let mut tx = service.begin(cx).await.map_err(unknown)?;
        let row: Result<Option<(Value, Value)>, sqlx::Error> = sqlx::query_as(
            "SELECT before, summary FROM notes.agent_edit WHERE id = $1 AND note_id = $2",
        )
        .bind(edit)
        .bind(note)
        .fetch_optional(&mut *tx)
        .await;
        let _ = tx.rollback().await;
        let Some((before, summary)) = row.map_err(unknown)? else {
            return Ok(None);
        };
        let records: Vec<BlockRecord> = serde_json::from_value(before).map_err(unknown)?;
        let after = summary["result"]["changed_markdown"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        Ok(Some((crate::collab::ops::before_markdown(&records), after)))
    }
}

#[async_trait]
impl ApplyHandler for EditHandler {
    fn kind(&self) -> &'static str {
        EDIT_KIND
    }

    fn class(&self) -> ProposalClass {
        ProposalClass::LongText
    }

    async fn validate(
        &self,
        cx: &Ctx,
        view: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        no_reviewer_edits(edits)?;
        let deps = self.deps()?;
        Self::enabled(deps, cx)?;
        let note = target(view)?;
        let (ops, base_version, _) = operations(view)?;
        // Whether the operations resolve says what the page contains: a caller who cannot read
        // it learns nothing, and the proposal is stale for them.
        let Some(loaded) = Self::readable(deps, cx, note).await? else {
            return Err(ApplyError::Stale { current: json!({}) });
        };
        let reply = self
            .ops(deps)
            .call(
                note,
                DocRequest::ValidateOps {
                    ops,
                    base_version,
                    write: true,
                },
                &caller(cx),
            )
            .await;
        let value = match reply {
            Ok(value) => value,
            Err(OpError::NotFound) => return Err(ApplyError::Stale { current: json!({}) }),
            Err(error) => return Err(from_op_error(error)),
        };
        if value["resolved"] != Value::Bool(true) {
            return Err(ApplyError::Stale {
                current: json!({
                    "doc_version": value["doc_version"],
                    "outline": value["outline"],
                }),
            });
        }
        let mut current = Map::new();
        current.insert("body".to_owned(), value["before_md"].clone());
        let policy_floor = if view.proposer.kind() == ActorKind::Agent {
            match effective_policy(&loaded).map_err(unknown)? {
                AgentPolicy::Direct => None,
                AgentPolicy::Review => Some(PolicyFloor::Review),
                AgentPolicy::ReadOnly => Some(PolicyFloor::Deny),
            }
        } else {
            None
        };
        Ok(Validated {
            version: value["doc_version"]
                .as_i64()
                .and_then(|v| Version::try_from(v).ok()),
            fields: vec!["body".to_owned()],
            field_classes: loaded
                .row
                .data_class
                .as_deref()
                .and_then(|class| class.parse::<DataClass>().ok())
                .into_iter()
                .collect(),
            current,
            policy_floor,
            acl: None,
        })
    }

    async fn apply(&self, cx: &Ctx, call: &ApplyCall<'_>) -> Result<Applied, ApplyError> {
        no_reviewer_edits(call.edits)?;
        let deps = self.deps()?;
        let view = call.view;
        let note = target(view)?;
        let (ops, base_version, reason) = operations(view)?;
        let value = self
            .ops(deps)
            .call(
                note,
                DocRequest::HandlerApply {
                    proposal: view.id.as_uuid(),
                    attempt: attempt(call.attempt),
                    proposer: view.proposer.clone(),
                    accountable: view.created_by.as_uuid(),
                    ops,
                    base_version,
                    reason,
                    proposal_key: Some(view.key.to_string()),
                },
                &caller(cx),
            )
            .await
            .map_err(from_op_error)?;
        serde_json::from_value(value).map_err(unknown)
    }

    async fn revert(&self, cx: &Ctx, call: &RevertCall<'_>) -> Result<Reverted, ApplyError> {
        let deps = self.deps()?;
        let view = call.view;
        let note = target(view)?;
        let inverse = &call.applied.inverse;
        let edit = match inverse["agent_edit_id"].as_str() {
            Some(id) => Some(Uuid::parse_str(id).map_err(unknown)?),
            // An apply that changed nothing has nothing to undo.
            None if inverse["noop"] == Value::Bool(true) => None,
            // A person's proposal leaves no record to revert from.
            None => return Err(ApplyError::Unsupported),
        };
        let value = self
            .ops(deps)
            .call(
                note,
                DocRequest::HandlerRevert {
                    proposal: view.id.as_uuid(),
                    attempt: attempt(call.attempt),
                    edit,
                },
                &caller(cx),
            )
            .await
            .map_err(from_op_error)?;
        serde_json::from_value(value).map_err(unknown)
    }

    async fn settle(
        &self,
        proposal_id: ProposalId,
        op: Operation,
        through: Attempt,
    ) -> Result<Settled, SettleError> {
        let unavailable = |error: &dyn std::fmt::Display| SettleError(error.to_string());
        let deps = self.deps().map_err(|e| unavailable(&e))?;
        let operation = match op {
            Operation::Apply => ledger::APPLY,
            Operation::Revert => ledger::REVERT,
        };
        let system = Ctx::system("notes.apply", Arc::clone(&deps.clock));
        let mut tx = Tx::begin(&deps.db, SCHEMA, &system)
            .await
            .map_err(|e| unavailable(&e))?;
        let id = proposal_id.as_uuid();
        let row = match ledger::lock(&mut tx, id, operation).await {
            Ok(row) => row,
            Err(error) => {
                let _ = tx.rollback().await;
                return Err(unavailable(&error));
            }
        };
        if let Some(result) = row.result {
            let _ = tx.rollback().await;
            return match op {
                Operation::Apply => serde_json::from_value(result).map(Settled::Applied),
                Operation::Revert => serde_json::from_value(result).map(Settled::Reverted),
            }
            .map_err(|e| unavailable(&e));
        }
        if let Err(error) = ledger::fence(&mut tx, id, operation, attempt(through)).await {
            let _ = tx.rollback().await;
            return Err(unavailable(&error));
        }
        tx.commit().await.map_err(|e| unavailable(&e))?;
        Ok(Settled::NotApplied)
    }

    async fn render_diff(&self, cx: &Ctx, view: &ProposalView) -> Result<DiffDoc, ApplyError> {
        let deps = self.deps()?;
        Self::enabled(deps, cx)?;
        let note = target(view)?;
        if Self::readable(deps, cx, note).await?.is_none() {
            return Err(refused(
                ErrorCode::NotFound,
                "the page does not exist or cannot be read",
            ));
        }
        let (before_md, after_md) =
            if let Some(recorded) = Self::recorded(deps, cx, note, view).await? {
                recorded
            } else {
                let validated = view
                    .validated
                    .as_ref()
                    .and_then(|v| v["body"].as_str())
                    .map(str::to_owned);
                let live = match operations(view) {
                    Ok((ops, base_version, _)) => self
                        .ops(deps)
                        .call(
                            note,
                            DocRequest::ValidateOps {
                                ops,
                                base_version,
                                write: false,
                            },
                            &caller(cx),
                        )
                        .await
                        .ok()
                        .filter(|v| v["resolved"] == Value::Bool(true)),
                    Err(_) => None,
                };
                let before = validated
                    .or_else(|| {
                        live.as_ref()
                            .and_then(|v| v["before_md"].as_str().map(str::to_owned))
                    })
                    .or_else(|| view.payload["before_md"].as_str().map(str::to_owned))
                    .unwrap_or_default();
                let after = live
                    .as_ref()
                    .and_then(|v| v["after_md"].as_str().map(str::to_owned))
                    .unwrap_or_else(|| proposed_text(view));
                (before, after)
            };
        Ok(DiffDoc::LongText {
            field: "body".to_owned(),
            before_md,
            after_md,
            proposed_md: None,
        })
    }
}
