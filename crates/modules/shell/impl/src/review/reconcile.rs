//! D9.2: settle every prior generation before replay, failure or identity lookup.
use super::{attempt, repo};
use crate::{LateDeps, ShellDeps, inbox::internal};
use futures_core::future::BoxFuture;
use serde_json::json;
use std::{collections::BTreeSet, sync::Arc, time::Duration};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::principal::PrincipalKind;
use wrapt_db::Tx;
use wrapt_jobs::{
    ActorRejection, JobActor, JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap,
    StaticSchedule,
};
use wrapt_shell_api::{Operation, ProposalId, Settled, ShellError};
const KIND: &str = "review.reconcile";

/// The durable-intent maintenance job.
#[must_use]
pub fn reconcile_job(late: LateDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: KIND,
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(300),
            critical: false,
        },
        Arc::new(Reconcile { late }),
    )
}
/// Every minute, with missed executions coalesced and no overlapping scheduled run.
#[must_use]
pub fn reconcile_schedule() -> StaticSchedule {
    StaticSchedule {
        name: KIND,
        cron: "* * * * *",
        timezone: "UTC",
        kind: KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
struct Reconcile {
    late: LateDeps,
}
impl JobHandler for Reconcile {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let deps = self
                .late
                .get()
                .ok_or_else(|| JobError::retryable("the shell is not wired yet"))?;
            run(deps, job)
                .await
                .map_err(|e| JobError::retryable(e.to_string()))
        })
    }
}
async fn run(deps: &ShellDeps, job: &JobCtx) -> Result<(), ShellError> {
    let cx = Ctx::system(KIND, deps.clock.clone());
    let lease = jiff::SignedDuration::try_from(deps.review.lease).map_err(internal)?;
    let cutoff =
        wrapt_core::Timestamp::from_jiff(cx.now().as_jiff().checked_sub(lease).map_err(internal)?);
    let mut after: Option<Uuid> = None;
    // The modules that could not say what became of a proposal. Nobody asks them again in this
    // run, so they do not hold up the proposals of others.
    let mut away = BTreeSet::new();
    for _ in 0..50 {
        let mut tx = Tx::begin(&deps.db, crate::SCHEMA, &cx)
            .await
            .map_err(internal)?;
        // Keyset paging visits even unregistered/temporarily unavailable kinds only once per run.
        let ids:Vec<Uuid>=sqlx::query_scalar("SELECT id FROM shell.proposal WHERE op IS NOT NULL AND last_attempt_at <= $1 AND ($2::uuid IS NULL OR id>$2) ORDER BY id LIMIT 200")
            .bind(cutoff).bind(after).fetch_all(&mut *tx).await.map_err(internal)?;
        tx.rollback().await.map_err(internal)?;
        for id in &ids {
            if job.cancelled().is_cancelled() {
                return Err(ShellError::Unavailable("cancelled".into()));
            }
            let mut tx = Tx::begin(&deps.db, crate::SCHEMA, &cx)
                .await
                .map_err(internal)?;
            let row:Option<repo::Row>=sqlx::query_as("SELECT * FROM shell.proposal WHERE id=$1 AND op IS NOT NULL AND last_attempt_at <= $2 FOR UPDATE SKIP LOCKED")
                .bind(id).bind(cutoff).fetch_optional(&mut *tx).await.map_err(internal)?;
            let Some(row) = row else {
                continue;
            };
            let module = row.kind.split('.').next().unwrap_or(&row.kind).to_owned();
            if away.contains(&module) {
                continue;
            }
            let actor = attempt::OpActor::from_row(&row)?;
            let reverting = row.op.as_deref() == Some("revert");
            let operation = if reverting {
                Operation::Revert
            } else {
                Operation::Apply
            };
            let Some(handler) = deps.registry.apply_handler(&row.kind) else {
                tracing::warn!(proposal_id=%row.id,kind=%row.kind,"proposal handler is not registered; reconciliation skipped");
                continue;
            };
            let settled = handler
                .settle(
                    ProposalId::from_uuid(row.id),
                    operation,
                    attempt::generation(&row)?,
                )
                .await;
            match settled {
                Ok(Settled::Applied(applied)) if !reverting => {
                    tx.rollback().await.map_err(internal)?;
                    attempt::record(deps, &cx, &row, Ok(applied)).await?;
                }
                Ok(Settled::Reverted(reverted)) if reverting => {
                    tx.rollback().await.map_err(internal)?;
                    attempt::record_revert(deps, &cx, &row, Ok(reverted)).await?;
                }
                Ok(Settled::NotApplied) => {
                    if row.op_attempts >= i64::from(deps.review.max_attempts) {
                        tx.rollback().await.map_err(internal)?;
                        attempt::settled_failure(
                            deps,
                            &cx,
                            &row,
                            if reverting {
                                "revert_unknown"
                            } else {
                                "apply_unknown"
                            },
                            "operation could not be confirmed",
                        )
                        .await?;
                        continue;
                    }
                    // Only NotApplied permits consulting current permissions or abandoning work.
                    let apply_cx = match rebuild(deps, job, &cx, &actor).await? {
                        Ok(cx) => cx,
                        Err(ActorRejection::Unavailable(message)) => {
                            tracing::warn!(proposal_id=%row.id, %message, "operation actor unavailable; reconciliation deferred");
                            continue;
                        }
                        Err(rejection) => {
                            let code = match rejection {
                                ActorRejection::GrantRevoked => "grant_revoked",
                                _ if reverting => "requester_inactive",
                                _ if row.decided_by.as_deref() == Some("policy") => {
                                    "actor_inactive"
                                }
                                _ => "approver_inactive",
                            };
                            tx.rollback().await.map_err(internal)?;
                            attempt::settled_failure(
                                deps,
                                &cx,
                                &row,
                                code,
                                "operation actor can no longer act",
                            )
                            .await?;
                            continue;
                        }
                    };
                    let started = attempt::begin(&mut tx, &apply_cx, row.id).await?;
                    tx.commit().await.map_err(internal)?;
                    attempt::run(deps, &apply_cx, &started).await?;
                }
                Ok(Settled::Uncertain) => {
                    // The effect may exist and can never be looked up: stop, never re-apply.
                    tx.rollback().await.map_err(internal)?;
                    attempt::settled_failure(
                        deps,
                        &cx,
                        &row,
                        attempt::OUTCOME_UNKNOWN,
                        "the outcome is unknown; check the destination before doing it again",
                    )
                    .await?;
                }
                Ok(_) => {
                    tracing::warn!(proposal_id=%row.id,"ledger returned another operation's result; reconciliation skipped");
                }
                Err(error) => {
                    tracing::warn!(proposal_id=%row.id,error=%error,"proposal settlement unavailable; reconciliation deferred");
                    away.insert(module);
                }
            }
        }
        after = ids.last().copied();
        if ids.len() < 200 {
            break;
        }
    }
    Ok(())
}

async fn rebuild(
    deps: &ShellDeps,
    job: &JobCtx,
    parent: &Ctx,
    actor: &attempt::OpActor,
) -> Result<Result<Ctx, ActorRejection>, ShellError> {
    if matches!(actor.actor, Actor::Agent { .. }) {
        let deadline = job
            .cx()
            .deadline()
            .ok_or_else(|| internal("reconcile job deadline missing"))?;
        return Ok(deps
            .identity
            .agent_job_context(JobActor {
                actor: &actor.actor,
                correlation_id: parent.correlation_id(),
                clock: &deps.clock,
                deadline,
            })
            .await);
    }
    if !matches!(actor.actor, Actor::User { .. }) {
        return Ok(Err(ActorRejection::Unavailable(
            "unsupported operation actor".into(),
        )));
    }
    let Some(mut principal) = deps
        .identity
        .principal_for(actor.actor.user_id(), PrincipalKind::Session)
        .await
        .map_err(internal)?
    else {
        return Ok(Err(ActorRejection::Inactive));
    };
    if let Some(scopes) = actor.scopes()? {
        principal = principal.with_scopes(scopes);
    }
    Ok(Ok(Ctx::builder(
        actor.actor.clone(),
        principal,
        deps.clock.clone(),
    )
    .correlation_id(parent.correlation_id())
    .build()
    .map_err(internal)?))
}
