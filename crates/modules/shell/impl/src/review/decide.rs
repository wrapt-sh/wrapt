//! Human decisions and transaction A of the durable apply/retry protocol.
use super::{attempt, read, repo};
use crate::{ShellDeps, inbox::internal};
use serde_json::Value;
use wrapt_core::principal::Role;
use wrapt_core::{Ctx, ErrorCode, HasErrorCode, Version};
use wrapt_db::Tx;
use wrapt_shell_api::{ApplyError, ProposalDecision, ProposalState, RejectReason, ShellError};

#[derive(Debug, thiserror::Error)]
pub(crate) enum DecideError {
    #[error(transparent)]
    Shell(#[from] ShellError),
    #[error("If-Match is required")]
    PreconditionRequired,
    #[error("proposal is stale")]
    Stale {
        current: Value,
        version: Version,
        target: Option<uuid::Uuid>,
    },
    #[error("revert conflict")]
    RevertConflict {
        current: Value,
        target: Option<uuid::Uuid>,
    },
    #[error("{message}")]
    Refused { code: ErrorCode, message: String },
    /// A refusal with a stable `reason` next to its closed code (ADR-0004): the pre-approval
    /// check, an edit nobody may make, a retry that is never allowed.
    #[error("{reason}: {message}")]
    Reasoned {
        code: ErrorCode,
        reason: String,
        message: String,
    },
}
impl HasErrorCode for DecideError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::Shell(e) => e.error_code(),
            Self::PreconditionRequired => ErrorCode::PreconditionRequired,
            Self::Stale { .. } => ErrorCode::ProposalStale,
            Self::RevertConflict { .. } => ErrorCode::RevertConflict,
            Self::Refused { code, .. } | Self::Reasoned { code, .. } => *code,
        }
    }
}

pub(crate) async fn revert(
    deps: &ShellDeps,
    cx: &Ctx,
    key: &str,
    expected: Option<Version>,
    note: Option<String>,
) -> Result<repo::Row, DecideError> {
    super::require_write(cx.principal())?;
    if super::is_agent(cx) {
        return Err(ShellError::Forbidden.into());
    }
    note_limit(note.as_deref())?;
    let expected = expected.ok_or(DecideError::PreconditionRequired)?;
    let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx)
        .await
        .map_err(internal)?;
    let row = read::row(&mut tx, cx.principal(), key, true).await?;
    if !matches!(row.state.as_str(), "applied" | "auto_applied") || row.op.is_some() {
        return Err(ShellError::Conflict("proposal cannot be reverted".into()).into());
    }
    if expected != row.version {
        return Err(ShellError::VersionConflict.into());
    }
    require_decider_write(deps, &mut tx, cx, &row).await?;
    if row.outcome_unknown() {
        return Err(DecideError::Reasoned {
            code: ErrorCode::Conflict,
            reason: "revert_refused".into(),
            message: "it is unknown whether this was undone; check the destination".into(),
        });
    }
    let applied = row
        .view()?
        .applied
        .ok_or_else(|| internal("applied result missing"))?;
    let deadline = applied
        .at
        .as_jiff()
        .checked_add(std::time::Duration::from_secs(30 * 86_400))
        .map_err(internal)?;
    if cx.now().as_jiff() > deadline {
        return Err(ShellError::Conflict("revert window has ended".into()).into());
    }
    set_op(&mut tx, cx, row.id, "revert").await?;
    let mut actor = attempt::OpActor::capture(cx);
    actor.note = note;
    sqlx::query(
        "UPDATE shell.proposal SET op_actor=$2,version=version+1,updated_at=$3 WHERE id=$1",
    )
    .bind(row.id)
    .bind(serde_json::to_value(actor).map_err(internal)?)
    .bind(cx.now())
    .execute(&mut *tx)
    .await
    .map_err(internal)?;
    let started = attempt::begin(&mut tx, cx, row.id).await?;
    tx.commit().await.map_err(internal)?;
    let (row, error) = attempt::run_revert(deps, cx, &started).await?;
    if let Some(error) = error {
        return Err(match error {
            ApplyError::Conflict { current } => DecideError::RevertConflict {
                current,
                target: row.target_id,
            },
            other => validate_error(other),
        });
    }
    Ok(row)
}

fn require_decider(cx: &Ctx, row: &repo::Row) -> Result<(), ShellError> {
    if super::is_agent(cx)
        || (!row.reviewers.contains(&cx.actor().user_id().as_uuid())
            && cx.principal().role != Role::Admin
            && !cx.principal().is_system())
    {
        Err(ShellError::Forbidden)
    } else {
        Ok(())
    }
}

/// The rebase is tentative until validate succeeds. A stale approval changes only its marker.
fn rebase(row: &mut repo::Row, target: Option<Version>) -> Option<Version> {
    if let Some(target) = target
        && row.base_version != Some(target)
    {
        let from = row.base_version;
        row.base_version = Some(target);
        from
    } else {
        None
    }
}
fn validate_error(error: ApplyError) -> DecideError {
    match error {
        ApplyError::Refused { code, message } => DecideError::Refused { code, message },
        ApplyError::Declined { reason, message } => DecideError::Reasoned {
            code: ErrorCode::Conflict,
            reason,
            message,
        },
        other => super::apply_error(other).into(),
    }
}

pub(crate) async fn approve(
    deps: &ShellDeps,
    cx: &Ctx,
    key: &str,
    expected: Option<Version>,
    edits: Option<Value>,
    note: Option<String>,
    target_version: Option<Version>,
) -> Result<repo::Row, DecideError> {
    super::require_write(cx.principal())?;
    note_limit(note.as_deref())?;
    let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx)
        .await
        .map_err(internal)?;
    let mut row = read::row(&mut tx, cx.principal(), key, true).await?;
    let expected = expected.ok_or(DecideError::PreconditionRequired)?;
    if !row.reviewable() {
        return Err(ShellError::Conflict("proposal is not reviewable".into()).into());
    }
    if expected != row.version {
        return Err(ShellError::VersionConflict.into());
    }
    require_decider(cx, &row)?;
    require_decider_write(deps, &mut tx, cx, &row).await?;
    let handler = deps
        .registry
        .apply_handler(&row.kind)
        .ok_or_else(|| ShellError::Invalid("proposal kind has no handler".into()))?;
    if let Some(edits) = &edits {
        if row.class == "outbound_action" {
            // ADR-0110 M3: only a kind that declares `editable`, and only for the person the
            // message is sent on behalf of; the edit's shape is the handler's. A kind that does
            // not declare it keeps today's refusal (422).
            if !handler.editable() {
                return Err(ShellError::Invalid(
                    "edits must name only the proposal's fields on a patch or long text".into(),
                )
                .into());
            }
            if cx.actor().user_id().as_uuid() != row.created_by {
                return Err(DecideError::Reasoned {
                    code: ErrorCode::Forbidden,
                    reason: "edit_not_allowed".into(),
                    message: "only the person this message is sent for can edit it".into(),
                });
            }
            if !edits.is_object() {
                return Err(ShellError::Invalid("edits must be an object".into()).into());
            }
        } else if !matches!(row.class.as_str(), "entity_patch" | "long_text")
            || !edits
                .as_object()
                .is_some_and(|e| e.keys().all(|f| row.fields.contains(f)))
        {
            return Err(ShellError::Invalid(
                "edits must name only the proposal's fields on a patch or long text".into(),
            )
            .into());
        }
    }
    // ADR-0090 amendment: the handler may refuse before anything changes; the transaction is
    // dropped, so the proposal stays pending and nothing is committed.
    let mut preview = row.view()?;
    if edits.is_some() {
        preview.edits.clone_from(&edits);
    }
    handler
        .validate_approval(cx, &preview)
        .await
        .map_err(validate_error)?;
    // The destination a creation's payload names now (after the reviewer's edits) must still be
    // the project it was proposed in (ADR-0112, Projects FU2).
    if row.class == "entity_create"
        && let Some(destination) = handler
            .destination_project(cx, &preview)
            .await
            .map_err(validate_error)?
        && destination
            != row
                .project_id
                .unwrap_or(wrapt_projects_api::DEFAULT_PROJECT_ID)
    {
        return Err(DecideError::Reasoned {
            code: ErrorCode::Conflict,
            reason: "project_changed".into(),
            message: "the project the proposal names changed since it was proposed".into(),
        });
    }
    let rebased_from = rebase(&mut row, target_version);
    let validated = match handler.validate(cx, &row.view()?, edits.as_ref()).await {
        Ok(v) => v,
        Err(ApplyError::Stale { current }) => {
            let version:Version=sqlx::query_scalar("UPDATE shell.proposal SET stale_at=$2,version=version+1,updated_at=$2 WHERE id=$1 RETURNING version").bind(row.id).bind(cx.now()).fetch_one(&mut *tx).await.map_err(internal)?;
            tx.commit().await.map_err(internal)?;
            return Err(DecideError::Stale {
                current,
                version,
                target: row.target_id,
            });
        }
        Err(error) => return Err(validate_error(error)),
    };
    let decision = ProposalDecision {
        by: cx.actor().clone(),
        at: cx.now(),
        reason_code: None,
        detail_code: None,
        note: note.clone(),
        edited: edits
            .as_ref()
            .is_some_and(|e| e.as_object().is_some_and(|e| !e.is_empty())),
        rebased_from,
    };
    sqlx::query("UPDATE shell.proposal SET base_version=$2,decided_by='user',decision=$3,edits=$4,validated=$5,stale_at=NULL,error=NULL WHERE id=$1")
        .bind(row.id).bind(validated.version).bind(serde_json::to_value(decision).map_err(internal)?).bind(&edits).bind(Value::Object(validated.current)).execute(&mut *tx).await.map_err(internal)?;
    let row = repo::transition(
        deps,
        &mut tx,
        cx,
        row.id,
        ProposalState::Pending,
        ProposalState::Approved,
        note.as_deref(),
    )
    .await?;
    super::inbox::resolve(deps, &mut tx, &row).await?;
    set_op(&mut tx, cx, row.id, "apply").await?;
    let started = attempt::begin(&mut tx, cx, row.id).await?;
    tx.commit().await.map_err(internal)?;
    Ok(Box::pin(attempt::run(deps, cx, &started)).await?)
}

pub(crate) async fn retry(
    deps: &ShellDeps,
    cx: &Ctx,
    key: &str,
    expected: Option<Version>,
    target_version: Option<Version>,
) -> Result<repo::Row, DecideError> {
    super::require_write(cx.principal())?;
    let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx)
        .await
        .map_err(internal)?;
    let mut row = read::row(&mut tx, cx.principal(), key, true).await?;
    let expected = expected.ok_or(DecideError::PreconditionRequired)?;
    if row.state != "failed" || row.op.is_some() {
        return Err(ShellError::Conflict("proposal cannot be retried".into()).into());
    }
    if expected != row.version {
        return Err(ShellError::VersionConflict.into());
    }
    require_decider(cx, &row)?;
    require_decider_write(deps, &mut tx, cx, &row).await?;
    // The effect of an `outcome_unknown` failure cannot be told apart from success: a person
    // checks the destination and composes a new action instead (ADR-0090 amendment).
    if row.outcome_unknown() {
        return Err(DecideError::Reasoned {
            code: ErrorCode::Conflict,
            reason: "retry_refused".into(),
            message: "the outcome is unknown; check the destination and create a new action".into(),
        });
    }
    let rebased_from = rebase(&mut row, target_version);
    let handler = deps
        .registry
        .apply_handler(&row.kind)
        .ok_or_else(|| ShellError::Invalid("proposal kind has no handler".into()))?;
    let validated = match handler.validate(cx, &row.view()?, row.edits.as_ref()).await {
        Ok(v) => v,
        Err(ApplyError::Stale { current }) => {
            return Err(DecideError::Stale {
                current,
                version: row.version,
                target: row.target_id,
            });
        }
        Err(error) => return Err(validate_error(error)),
    };
    let mut decision: ProposalDecision = serde_json::from_value(
        row.decision
            .clone()
            .ok_or_else(|| internal("decision missing"))?,
    )
    .map_err(internal)?;
    if rebased_from.is_some() {
        decision.rebased_from = rebased_from;
    }
    sqlx::query("UPDATE shell.proposal SET base_version=$2,validated=$3,decision=$4,stale_at=NULL,version=version+1,updated_at=$5 WHERE id=$1")
        .bind(row.id).bind(validated.version).bind(Value::Object(validated.current)).bind(serde_json::to_value(decision).map_err(internal)?).bind(cx.now()).execute(&mut *tx).await.map_err(internal)?;
    set_op(&mut tx, cx, row.id, "retry").await?;
    let started = attempt::begin(&mut tx, cx, row.id).await?;
    tx.commit().await.map_err(internal)?;
    Ok(Box::pin(attempt::run(deps, cx, &started)).await?)
}

pub(crate) async fn set_op(
    tx: &mut Tx,
    cx: &Ctx,
    id: uuid::Uuid,
    op: &str,
) -> Result<(), ShellError> {
    sqlx::query("UPDATE shell.proposal SET op=$2,op_actor=$3,op_attempts=0 WHERE id=$1")
        .bind(id)
        .bind(op)
        .bind(serde_json::to_value(attempt::OpActor::capture(cx)).map_err(internal)?)
        .execute(&mut **tx)
        .await
        .map_err(internal)?;
    Ok(())
}
pub(crate) fn note_limit(note: Option<&str>) -> Result<(), ShellError> {
    if note.is_some_and(|n| n.chars().count() > 2000) {
        Err(ShellError::Invalid(
            "note must be at most 2000 characters".into(),
        ))
    } else {
        Ok(())
    }
}
fn detail_valid(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}

pub(crate) async fn reject(
    deps: &ShellDeps,
    cx: &Ctx,
    key: &str,
    expected: Option<Version>,
    reason: RejectReason,
    detail: Option<String>,
    note: Option<String>,
) -> Result<repo::Row, DecideError> {
    super::require_write(cx.principal())?;
    note_limit(note.as_deref())?;
    if detail.as_deref().is_some_and(|d| !detail_valid(d)) {
        return Err(
            ShellError::Invalid("detail_code must match [a-z][a-z0-9_]{0,63}".into()).into(),
        );
    }
    let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx)
        .await
        .map_err(internal)?;
    let row = read::row(&mut tx, cx.principal(), key, true).await?;
    let expected = expected.ok_or(DecideError::PreconditionRequired)?;
    if expected != row.version {
        return Err(ShellError::VersionConflict.into());
    }
    if !row.reviewable() {
        return Err(ShellError::Conflict("proposal is not reviewable".into()).into());
    }
    if super::is_agent(cx)
        || (!row.reviewers.contains(&cx.actor().user_id().as_uuid())
            && cx.principal().role != Role::Admin
            && !cx.principal().is_system())
    {
        return Err(ShellError::Forbidden.into());
    }
    require_decider_write(deps, &mut tx, cx, &row).await?;
    let decision = ProposalDecision {
        by: cx.actor().clone(),
        at: cx.now(),
        reason_code: Some(reason),
        detail_code: detail,
        note: note.clone(),
        edited: false,
        rebased_from: None,
    };
    sqlx::query("UPDATE shell.proposal SET decided_by='user',decision=$2 WHERE id=$1")
        .bind(row.id)
        .bind(serde_json::to_value(decision).map_err(internal)?)
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
    let mut row = repo::transition(
        deps,
        &mut tx,
        cx,
        row.id,
        ProposalState::Pending,
        ProposalState::Rejected,
        note.as_deref(),
    )
    .await?;
    super::inbox::resolve(deps, &mut tx, &row).await?;
    // Fetch history under the same lock and read rule for the decision response.
    row.history = read::row(&mut tx, cx.principal(), key, false)
        .await?
        .history;
    tx.commit().await.map_err(internal)?;
    Ok(row)
}

pub(crate) async fn withdraw(
    deps: &ShellDeps,
    cx: &Ctx,
    key: &str,
    expected: Option<Version>,
    note: Option<String>,
) -> Result<repo::Row, DecideError> {
    super::require_write(cx.principal())?;
    note_limit(note.as_deref())?;
    let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx)
        .await
        .map_err(internal)?;
    let row = read::row(&mut tx, cx.principal(), key, true).await?;
    if super::is_agent(cx) && expected.is_none() {
        return Err(DecideError::PreconditionRequired);
    }
    if expected.is_some_and(|v| v != row.version) {
        return Err(ShellError::VersionConflict.into());
    }
    if !row.reviewable() {
        return Err(ShellError::Conflict("proposal is not reviewable".into()).into());
    }
    let allowed = if super::is_agent(cx) {
        super::source(cx, None)? == row.source_ref
    } else {
        cx.actor().user_id().as_uuid() == row.created_by
            || cx.principal().role == Role::Admin
            || cx.principal().is_system()
    };
    if !allowed {
        return Err(ShellError::Forbidden.into());
    }
    let mut row = repo::transition(
        deps,
        &mut tx,
        cx,
        row.id,
        ProposalState::Pending,
        ProposalState::Withdrawn,
        note.as_deref(),
    )
    .await?;
    super::inbox::resolve(deps, &mut tx, &row).await?;
    row.history = read::row(&mut tx, cx.principal(), key, false)
        .await?
        .history;
    tx.commit().await.map_err(internal)?;
    Ok(row)
}

pub(crate) async fn require_decider_write(
    deps: &ShellDeps,
    tx: &mut Tx,
    cx: &Ctx,
    row: &repo::Row,
) -> Result<(), ShellError> {
    if let Some(id) = row.target_id {
        let acl = deps
            .graph
            .entity_acl(tx, cx.principal(), &[id])
            .await
            .map_err(internal)?
            .remove(&id)
            .ok_or(ShellError::NotFound)?;
        super::require_target_write(cx.principal(), id, &acl.module, &acl.acl)
    } else {
        super::require_target_write(
            cx.principal(),
            uuid::Uuid::nil(),
            &row.target_module,
            &row.acl()?,
        )
    }
}
