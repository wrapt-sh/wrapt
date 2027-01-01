//! D9: durable generations, unlocked module calls, and non-authorizing result recording.
use super::repo;
use crate::{ShellDeps, inbox::internal};
use serde::{Deserialize, Serialize};
use serde_json::json;
use wrapt_core::actor::Actor;
use wrapt_core::principal::{DataClass, Principal, PrincipalKind, Role, ScopeSet};
use wrapt_core::{Ctx, ErrorCode};
use wrapt_db::Tx;
use wrapt_graph::EntityMetaPatch;
use wrapt_shell_api::{
    Applied, ApplyCall, ApplyError, Attempt, ProposalState, RevertCall, Reverted, ShellError,
};

/// Scopes belong to the credential which decided, including an explicitly empty scope set.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct OpActor {
    pub actor: Actor,
    pub scopes: Option<Vec<String>>,
    #[serde(default)]
    pub note: Option<String>,
}
impl OpActor {
    pub(crate) fn capture(cx: &Ctx) -> Self {
        Self {
            actor: cx.actor().clone(),
            scopes: cx
                .principal()
                .scopes
                .as_ref()
                .map(|s| s.iter().map(ToString::to_string).collect()),
            note: None,
        }
    }
    pub(crate) fn from_row(row: &repo::Row) -> Result<Self, ShellError> {
        serde_json::from_value(
            row.op_actor
                .clone()
                .ok_or_else(|| internal("operation actor missing"))?,
        )
        .map_err(internal)
    }
    /// Recording authorizes nothing: do not consult identity or the target's live read rule.
    pub(crate) fn recording_context(
        &self,
        deps: &ShellDeps,
        parent: &Ctx,
    ) -> Result<Ctx, ShellError> {
        Ctx::builder(
            self.actor.clone(),
            Principal::new(self.actor.user_id(), Role::Member, PrincipalKind::Session),
            deps.clock.clone(),
        )
        .correlation_id(parent.correlation_id())
        .build()
        .map_err(internal)
    }
    pub(crate) fn scopes(&self) -> Result<Option<ScopeSet>, ShellError> {
        self.scopes
            .as_ref()
            .map(|scopes| scopes.iter().map(|s| s.parse().map_err(internal)).collect())
            .transpose()
    }
}

pub(crate) fn generation(row: &repo::Row) -> Result<Attempt, ShellError> {
    Ok(Attempt(u64::try_from(row.attempt).map_err(internal)?))
}

/// Called inside transaction A; no call to a handler is made before its commit.
pub(crate) async fn begin(tx: &mut Tx, cx: &Ctx, id: uuid::Uuid) -> Result<repo::Row, ShellError> {
    sqlx::query_as("UPDATE shell.proposal SET attempt=attempt+1, op_attempts=op_attempts+1, last_attempt_at=$2 WHERE id=$1 AND op IS NOT NULL RETURNING *")
        .bind(id).bind(cx.now()).fetch_one(&mut **tx).await.map_err(internal)
}

/// Tx captures its event actor at BEGIN. Reopen and re-lock if the current intent belongs
/// to another actor, so both history and emitted events use the locked intent's identity.
async fn lock_for_recording(
    deps: &ShellDeps,
    parent: &Ctx,
    id: uuid::Uuid,
) -> Result<(Tx, repo::Row, Ctx), ShellError> {
    let mut cx = parent.clone();
    loop {
        let mut tx = Tx::begin(&deps.db, crate::SCHEMA, &cx)
            .await
            .map_err(internal)?;
        let row = repo::lock_by_id(&mut tx, id).await?;
        let current = OpActor::from_row(&row)?.recording_context(deps, parent)?;
        if tx.actor() == Some(current.actor()) {
            return Ok((tx, row, current));
        }
        tx.rollback().await.map_err(internal)?;
        cx = current;
    }
}

/// The caller has committed A and released every shell connection and lock.
pub(crate) async fn run(
    deps: &ShellDeps,
    cx: &Ctx,
    started: &repo::Row,
) -> Result<repo::Row, ShellError> {
    if started.op.as_deref() == Some("revert") {
        return run_revert(deps, cx, started).await.map(|(row, _)| row);
    }
    let handler = deps
        .registry
        .apply_handler(&started.kind)
        .ok_or_else(|| internal("apply handler missing"))?;
    let view = started.view()?;
    // Before every fresh effect (the first attempt, a retry and a reconciled one: the last two run
    // only when nothing was applied): a creation whose destination now differs from the project
    // it was approved in is declined, nothing applied (ADR-0112, Projects FU2).
    let moved = if started.class == "entity_create" {
        match handler.destination_project(cx, &view).await {
            Ok(Some(now))
                if now
                    != started
                        .project_id
                        .unwrap_or(wrapt_projects_api::DEFAULT_PROJECT_ID) =>
            {
                Some(ApplyError::Declined {
                    reason: "project_changed".into(),
                    message: "project.mismatch: the project the proposal names changed since it was approved"
                        .into(),
                })
            }
            Err(error) => Some(error),
            _ => None,
        }
    } else {
        None
    };
    let result = match moved {
        Some(error) => Err(error),
        None => {
            handler
                .apply(
                    cx,
                    &ApplyCall {
                        view: &view,
                        edits: view.edits.as_ref(),
                        attempt: generation(started)?,
                    },
                )
                .await
        }
    };
    record(deps, cx, started, result).await
}

/// Transaction B records a committed effect even after the deciding user loses access.
pub(crate) async fn record(
    deps: &ShellDeps,
    parent: &Ctx,
    started: &repo::Row,
    result: Result<Applied, ApplyError>,
) -> Result<repo::Row, ShellError> {
    let (mut tx, row, cx) = lock_for_recording(deps, parent, started.id).await?;
    if row.op == started.op
        && (matches!(row.state.as_str(), "approved" | "failed") || policy_intent(&row))
        && matches!(row.op.as_deref(), Some("apply" | "retry"))
    {
        match result {
            Ok(applied) => {
                applied_in(deps, &mut tx, &cx, &row, applied).await?;
            }
            Err(error)
                if row.attempt == started.attempt
                    && error.is_certain()
                    && !matches!(error, ApplyError::Fenced) =>
            {
                let (code, message) = certain_error(error);
                failed_in(deps, &mut tx, &cx, &row, code, &message).await?;
            }
            // Unknown cannot prove absence of an effect; Fenced belongs to settlement.
            Err(_) => {}
        }
    }
    let row = repo::with_history(&mut tx, started.id).await?;
    tx.commit().await.map_err(internal)?;
    Ok(row)
}

async fn applied_in(
    deps: &ShellDeps,
    tx: &mut Tx,
    cx: &Ctx,
    row: &repo::Row,
    applied: Applied,
) -> Result<(), ShellError> {
    if row.class == "entity_create" {
        let id = applied
            .created_id
            .ok_or_else(|| internal("created entity id missing"))?;
        applied
            .created_ref
            .as_ref()
            .ok_or_else(|| internal("created entity ref missing"))?;
        let acl = deps
            .graph
            .entity_acl_any(tx, &[id])
            .await
            .map_err(internal)?
            .remove(&id)
            .ok_or_else(|| internal("created entity missing from graph"))?
            .acl;
        sqlx::query(
            "UPDATE shell.proposal SET visibility=$2,acl_principals=$3,data_class=$4 WHERE id=$1",
        )
        .bind(row.id)
        .bind(acl.visibility.as_str())
        .bind(&acl.principals)
        .bind(acl.data_class.map(DataClass::as_str))
        .execute(&mut **tx)
        .await
        .map_err(internal)?;
        deps.graph
            .update_entity(
                tx,
                row.id,
                EntityMetaPatch {
                    acl: Some(acl),
                    ..Default::default()
                },
            )
            .await
            .map_err(internal)?;
    }
    sqlx::query("UPDATE shell.proposal SET applied=$2,error=NULL,op=NULL WHERE id=$1")
        .bind(row.id)
        .bind(serde_json::to_value(applied).map_err(internal)?)
        .execute(&mut **tx)
        .await
        .map_err(internal)?;
    repo::transition(
        deps,
        tx,
        cx,
        row.id,
        row.state()?,
        if policy_intent(row) {
            ProposalState::AutoApplied
        } else {
            ProposalState::Applied
        },
        None,
    )
    .await?;
    Ok(())
}

/// Nobody can say whether the operation took effect, and asking again does not help.
pub(crate) const OUTCOME_UNKNOWN: &str = "outcome_unknown";

/// Used only after a latest certain error, a definitive NotApplied settlement, or a settlement
/// that says that nobody knows. The last one ends the operation for good: nobody starts it again,
/// neither a person nor the queue.
pub(crate) async fn failed_in(
    deps: &ShellDeps,
    tx: &mut Tx,
    cx: &Ctx,
    row: &repo::Row,
    code: &str,
    message: &str,
) -> Result<(), ShellError> {
    let unknown = code == OUTCOME_UNKNOWN;
    if policy_intent(row) && !unknown {
        return fallback_in(deps, tx, cx, row, code).await;
    }
    let op = row
        .op
        .as_deref()
        .ok_or_else(|| internal("operation missing"))?;
    sqlx::query("UPDATE shell.proposal SET error=$2,op=NULL WHERE id=$1")
        .bind(row.id)
        .bind(json!({"op":op,"code":code,"message":message,"at":cx.now()}))
        .execute(&mut **tx)
        .await
        .map_err(internal)?;
    if matches!(row.state.as_str(), "approved" | "pending") {
        let failed = ProposalState::Failed;
        repo::transition(deps, tx, cx, row.id, row.state()?, failed, None).await?;
    } else {
        // A retry's certain failure is bookkeeping, not a forbidden failed -> failed edge.
        sqlx::query("UPDATE shell.proposal SET version=version+1,updated_at=$2 WHERE id=$1")
            .bind(row.id)
            .bind(cx.now())
            .execute(&mut **tx)
            .await
            .map_err(internal)?;
    }
    // Whoever undoes something hears at once why it did not work, unless nobody knows.
    if op != "revert" || unknown {
        super::inbox::raise_failed(deps, tx, cx, row, unknown).await?;
    }
    Ok(())
}

fn policy_intent(row: &repo::Row) -> bool {
    row.state == "pending"
        && row.decided_by.as_deref() == Some("policy")
        && row.op.as_deref() == Some("apply")
}

/// Absence of a module effect must be certain before making an intent reviewable.
async fn fallback_in(
    deps: &ShellDeps,
    tx: &mut Tx,
    cx: &Ctx,
    row: &repo::Row,
    code: &str,
) -> Result<(), ShellError> {
    let mut policy = row
        .policy_outcome
        .clone()
        .ok_or_else(|| internal("policy outcome missing"))?;
    policy["fallback"] = json!({"code":code});
    let row: repo::Row = sqlx::query_as(
        "UPDATE shell.proposal SET decided_by=NULL,op=NULL,policy_outcome=$2, \
         version=version+1,updated_at=$3 WHERE id=$1 RETURNING *",
    )
    .bind(row.id)
    .bind(policy)
    .bind(cx.now())
    .fetch_one(&mut **tx)
    .await
    .map_err(internal)?;
    super::inbox::raise_request(deps, tx, cx, &row, None).await
}

/// Request paths use the certain error for their status after its durable recording.
pub(crate) async fn run_revert(
    deps: &ShellDeps,
    cx: &Ctx,
    started: &repo::Row,
) -> Result<(repo::Row, Option<ApplyError>), ShellError> {
    let handler = deps
        .registry
        .apply_handler(&started.kind)
        .ok_or_else(|| internal("revert handler missing"))?;
    let view = started.view()?;
    let applied = view
        .applied
        .as_ref()
        .ok_or_else(|| internal("applied result missing"))?;
    let result = handler
        .revert(
            cx,
            &RevertCall {
                view: &view,
                applied,
                attempt: generation(started)?,
            },
        )
        .await;
    let error = result
        .as_ref()
        .err()
        .filter(|e| e.is_certain() && !matches!(e, ApplyError::Fenced))
        .cloned();
    let row = record_revert(deps, cx, started, result).await?;
    let error = error
        .filter(|_| row.attempt == started.attempt && row.op.is_none() && row.state != "reverted");
    Ok((row, error))
}

pub(crate) async fn record_revert(
    deps: &ShellDeps,
    parent: &Ctx,
    started: &repo::Row,
    result: Result<Reverted, ApplyError>,
) -> Result<repo::Row, ShellError> {
    let (mut tx, row, cx) = lock_for_recording(deps, parent, started.id).await?;
    if row.op == started.op && row.op.as_deref() == Some("revert") {
        let actor = OpActor::from_row(&row)?;
        match result {
            Ok(_) => {
                sqlx::query("UPDATE shell.proposal SET op=NULL,error=NULL WHERE id=$1")
                    .bind(row.id)
                    .execute(&mut *tx)
                    .await
                    .map_err(internal)?;
                repo::transition(
                    deps,
                    &mut tx,
                    &cx,
                    row.id,
                    row.state()?,
                    ProposalState::Reverted,
                    actor.note.as_deref(),
                )
                .await?;
            }
            Err(error)
                if row.attempt == started.attempt
                    && error.is_certain()
                    && !matches!(error, ApplyError::Fenced) =>
            {
                let (code, message) = match error {
                    ApplyError::Conflict { .. } => {
                        (ErrorCode::RevertConflict.as_str(), "target changed".into())
                    }
                    other => certain_error(other),
                };
                failed_in(deps, &mut tx, &cx, &row, code, &message).await?;
            }
            Err(_) => {}
        }
    }
    let row = repo::with_history(&mut tx, started.id).await?;
    tx.commit().await.map_err(internal)?;
    Ok(row)
}

fn certain_error(error: ApplyError) -> (&'static str, String) {
    match error {
        ApplyError::Refused { code, message } => (code.as_str(), message),
        ApplyError::Stale { .. } => (
            ErrorCode::ProposalStale.as_str(),
            "proposal is stale".into(),
        ),
        ApplyError::Conflict { .. } => (ErrorCode::Conflict.as_str(), "target changed".into()),
        ApplyError::Declined { message, .. } => (ErrorCode::Conflict.as_str(), message),
        ApplyError::Unsupported => (
            ErrorCode::Conflict.as_str(),
            "operation is unsupported".into(),
        ),
        ApplyError::Unknown(_) | ApplyError::Fenced => {
            unreachable!("uncertain/fenced calls are never failed")
        }
    }
}

/// Settlement failures have stable codes beyond the handler's ErrorCode set.
pub(crate) async fn settled_failure(
    deps: &ShellDeps,
    parent: &Ctx,
    started: &repo::Row,
    code: &str,
    message: &str,
) -> Result<(), ShellError> {
    let (mut tx, row, cx) = lock_for_recording(deps, parent, started.id).await?;
    if row.op == started.op && row.attempt == started.attempt {
        failed_in(deps, &mut tx, &cx, &row, code, message).await?;
    }
    tx.commit().await.map_err(internal)
}
