//! The workflow of a run (AG7 D1, D5): `prepare`, the body's steps, `finish`, and `abort` as
//! compensation. The engine decides how a run ends; a body only returns where to go next or why
//! it cannot.

use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use wrapt_core::id::UserId;
use wrapt_core::principal::PrincipalKind;
use wrapt_core::time::Timestamp;
use wrapt_jobs::{Next, StepCx, StepError, Workflow};
use wrapt_loops_api::{
    ErrorClass, LoopClass, LoopStatus, PauseCause, RunMode, RunStatus, TriggerKind,
};

use super::access;
use super::body::{ABORT, BodyNext, FINISH, PREPARE, RunBody, RunData};
use super::cx::RunCx;
use super::error::RunError;
use super::events::emit_run;
use super::finish::{Ending, end_run};
use super::grant::{self, GrantRequest};
use super::store;
use crate::events::RUN_STARTED;
use crate::{LoopsDeps, SCHEMA};

/// The pauses before the first, second and third retry of a transient failure (LOOP-FR-24).
const BACKOFF_MINUTES: [i64; 3] = [1, 4, 15];

/// A run body as an ADR-0007 workflow of kind `loops.execute.<id>`.
pub struct LoopWorkflow<B: RunBody> {
    body: B,
    deps: LoopsDeps,
}

impl<B: RunBody> LoopWorkflow<B> {
    pub(crate) fn new(body: B, deps: LoopsDeps) -> Self {
        Self { body, deps }
    }
}

impl<B: RunBody> Workflow for LoopWorkflow<B> {
    const KIND: &'static str = B::KIND;
    const VERSION: u32 = 1;
    const SCHEMA: wrapt_db::Schema = SCHEMA;
    const START: &'static str = PREPARE;
    const STEPS: &'static [&'static str] = B::STEPS;
    const COMPENSATE: Option<&'static str> = Some(ABORT);
    const TIMEOUT: Duration = B::TIMEOUT;
    const MAX_ATTEMPTS: u32 = B::MAX_ATTEMPTS;

    type Data = RunData;

    fn queue(&self, _step: &str) -> &'static str {
        self.body.queue()
    }

    fn step<'a>(
        &'a self,
        step: &'a str,
        cx: &'a mut StepCx<RunData>,
    ) -> BoxFuture<'a, Result<Next, StepError>> {
        Box::pin(async move {
            match step {
                PREPARE => Box::pin(self.prepare(cx)).await,
                FINISH => self.finish(cx).await,
                ABORT => self.abort(cx).await,
                other => self.body_step(other, cx).await,
            }
        })
    }
}

/// A store failure inside a step: the job engine retries the step, the run is not ended.
fn retry(error: impl std::fmt::Display) -> StepError {
    tracing::error!(error = %error, "loops run step store error");
    StepError::retryable("the loops store is unavailable")
}

fn plus_secs(at: Timestamp, secs: i64) -> Timestamp {
    Timestamp::from_jiff(
        at.as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(secs))
            .unwrap_or(at.as_jiff()),
    )
}

impl<B: RunBody> LoopWorkflow<B> {
    /// The first step after `prepare`.
    fn first_step() -> &'static str {
        B::STEPS.get(1).copied().unwrap_or(FINISH)
    }

    /// The `'static` name of `step` for a `Next` that returns to it.
    fn static_step(step: &str) -> &'static str {
        B::STEPS
            .iter()
            .copied()
            .find(|s| *s == step)
            .unwrap_or(PREPARE)
    }

    /// Ends the run in the step's own transaction and completes the workflow.
    async fn end(&self, rcx: &mut RunCx<'_>, ending: Ending) -> Result<Next, StepError> {
        let ctx = rcx.step.ctx().clone();
        let run_id = rcx.run.id;
        let tx = rcx.tx().await.map_err(retry)?;
        end_run(&self.deps, tx, &ctx, run_id, ending)
            .await
            .map_err(retry)?;
        Ok(Next::Complete)
    }

    // ----- prepare ---------------------------------------------------------------------

    async fn prepare(&self, cx: &mut StepCx<RunData>) -> Result<Next, StepError> {
        let deps = &self.deps;
        let ctx = cx.ctx().clone();
        let Some(mut rcx) = RunCx::load(deps, cx).await.map_err(retry)? else {
            return Ok(Next::Complete);
        };
        if rcx.run.is_final() {
            return Ok(Next::Complete);
        }
        let class = rcx.version.class().map_err(retry)?;
        let mode = rcx.run.mode();
        let now = ctx.now();

        if rcx.run.status() == RunStatus::Queued {
            // The loop must be in a state that runs: active, or paused when a person asked.
            let loop_status = rcx.loop_row.status.clone();
            // A freeze stops everything, as at admission (`start`): a run admitted before it
            // does not start, manual or test, and neither does the next one in the queue.
            if loop_status == LoopStatus::Paused.as_str() {
                match rcx.loop_row.pause_cause().map_err(retry)? {
                    Some(PauseCause::Frozen) => {
                        return self.end(&mut rcx, Ending::skipped("frozen")).await;
                    }
                    Some(PauseCause::Moving) => {
                        return self.end(&mut rcx, Ending::skipped("moving")).await;
                    }
                    _ => {}
                }
            }
            let allowed = mode == RunMode::Test
                || loop_status == LoopStatus::Active.as_str()
                || (loop_status == LoopStatus::Paused.as_str()
                    && rcx.run.trigger_kind() == TriggerKind::Manual);
            if !allowed {
                return self.end(&mut rcx, Ending::skipped("loop_not_active")).await;
            }

            // The effective permission is the owner's intersected with the declaration.
            let owner = UserId::from_uuid(rcx.loop_row.owner_id);
            let principal = deps
                .identity
                .principal_for(owner, PrincipalKind::Session)
                .await
                .map_err(retry)?;
            let lost = match &principal {
                None => Some("The owner is no longer an active member.".to_owned()),
                Some(p) => access::gap(p, &rcx.definition),
            };
            let principal = match (principal, lost) {
                (Some(p), None) => p,
                (_, lost) => {
                    let reason = lost.unwrap_or_default();
                    return self
                        .end(
                            &mut rcx,
                            Ending::failed(ErrorClass::PermissionRevoked, reason),
                        )
                        .await;
                }
            };

            // The plugin tools the version names are still offered, as declared, and a run of
            // the owner holds the classes they need (PL8-4 D5). A lookup that fails retries.
            match crate::plugin_tools::ensure(
                deps.plugin_tools.as_ref(),
                &ctx,
                &rcx.definition,
                &principal,
                rcx.loop_row.project_id,
            )
            .await
            {
                Ok(()) => {}
                Err(RunError::Store(message)) => return Err(retry(message)),
                Err(error) => {
                    let class = error.class().unwrap_or(ErrorClass::ExecutorError);
                    return self
                        .end(&mut rcx, Ending::failed(class, error.message()))
                        .await;
                }
            }

            let wall_clock = i64::from(rcx.definition.limits.wall_clock_minutes.unwrap_or(10));
            let deadline = plus_secs(now, wall_clock * 60);
            let classes: Vec<String> = grant::run_classes(&principal, &rcx.definition)
                .iter()
                .map(|c| c.as_str().to_owned())
                .collect();
            let run_id = rcx.run.id;
            let loop_row = rcx.loop_row.clone();
            let tx = rcx.tx().await.map_err(retry)?;
            sqlx::query(
                "UPDATE loops.run
                 SET status = 'running', started_at = $2, deadline_at = $3, attempt = 1,
                     content_acl = $4, content_classes = $5
                 WHERE id = $1",
            )
            .bind(run_id)
            .bind(now)
            .bind(deadline)
            .bind(vec![owner.as_uuid()])
            .bind(&classes)
            .execute(&mut **tx)
            .await
            .map_err(retry)?;
            deps.graph
                .update_entity(
                    tx,
                    run_id,
                    wrapt_graph::EntityMetaPatch {
                        title: None,
                        chip_state: Some(Some(RunStatus::Running.as_str().to_owned())),
                        acl: None,
                    },
                )
                .await
                .map_err(retry)?;
            store::append_event(tx, run_id, now, "status", json!({"status": "running"}))
                .await
                .map_err(retry)?;
            let started = store::run_by_id(tx, run_id, false)
                .await
                .map_err(retry)?
                .ok_or_else(|| retry("the run vanished"))?;
            emit_run(deps, tx, &loop_row, &started, RUN_STARTED)
                .await
                .map_err(retry)?;
            rcx.run = started;

            // A loop that drafts mail while Mail is not enabled runs without it, and says so.
            if rcx.mail_dropped() {
                let tx = rcx.tx().await.map_err(retry)?;
                store::append_event(
                    tx,
                    run_id,
                    now,
                    "note",
                    json!({
                        "code": "mail_unavailable",
                        "message": "Mail is not enabled: this run has no mail tools and drafts no mail."
                    }),
                )
                .await
                .map_err(retry)?;
            }

            // `workflow` and `agent` runs hold their grant in the worker; the host issues a
            // sandbox run's own (D8).
            if class != LoopClass::Sandbox {
                let run_ref = rcx.run_ref().to_owned();
                let granted = grant::issue(
                    deps,
                    &ctx,
                    GrantRequest {
                        owner,
                        owner_principal: &principal,
                        run_ref: &run_ref,
                        definition: &rcx.definition,
                        allowed_tools: &rcx.version.allowed_tools,
                        version_policies: &rcx.version.policies,
                        mode,
                        deadline,
                        project_id: rcx.loop_row.project_id,
                    },
                )
                .await;
                match granted {
                    Ok(id) => {
                        let tx = rcx.tx().await.map_err(retry)?;
                        sqlx::query("UPDATE loops.run SET grant_id = $2 WHERE id = $1")
                            .bind(run_id)
                            .bind(id.as_uuid())
                            .execute(&mut **tx)
                            .await
                            .map_err(retry)?;
                        rcx.run.grant_id = Some(id.as_uuid());
                    }
                    Err(error) => return self.on_error(rcx, PREPARE, error).await,
                }
            }
        }

        match self.body.precondition(&rcx).await {
            Ok(true) => Ok(Next::Goto(Self::first_step())),
            Ok(false) => self.end(&mut rcx, Ending::skipped("precondition")).await,
            Err(error) => self.on_error(rcx, PREPARE, error).await,
        }
    }

    // ----- body steps ------------------------------------------------------------------

    async fn body_step(&self, step: &str, cx: &mut StepCx<RunData>) -> Result<Next, StepError> {
        let Some(mut rcx) = RunCx::load(&self.deps, cx).await.map_err(retry)? else {
            return Ok(Next::Complete);
        };
        if rcx.run.is_final() {
            return Ok(Next::Complete);
        }
        if rcx.cancelled().is_cancelled() {
            return Err(StepError::Cancelled);
        }
        if rcx.deadline_at().is_some_and(|d| rcx.now() >= d) && !self.body.runs_after_deadline(step)
        {
            let error = RunError::Timeout("The run passed its wall clock.".to_owned());
            return self.on_error(rcx, step, error).await;
        }
        match self.body.step(step, &mut rcx).await {
            Ok(BodyNext::Goto(next)) => Ok(Next::Goto(next)),
            Ok(BodyNext::Done) => Ok(Next::Goto(FINISH)),
            Ok(BodyNext::Sleep { until, then }) => Ok(Next::Sleep { until, then }),
            Ok(BodyNext::Await {
                signal,
                timeout,
                then,
                on_timeout,
            }) => Ok(Next::Await {
                signal,
                timeout,
                then,
                on_timeout,
            }),
            Err(error) => self.on_error(rcx, step, error).await,
        }
    }

    /// A body (or `prepare`) failed: retry a transient failure, end the run for any other.
    async fn on_error(
        &self,
        mut rcx: RunCx<'_>,
        step: &str,
        error: RunError,
    ) -> Result<Next, StepError> {
        match error {
            RunError::Store(_) => Err(StepError::retryable("the loops store is unavailable")),
            RunError::Transient {
                class,
                message,
                retry_after,
            } => {
                if let Some(until) = Self::plan_retry(&rcx, retry_after) {
                    let retries = rcx.step.data().retries;
                    rcx.step.data_mut().retries = retries + 1;
                    let (run_id, now) = (rcx.run.id, rcx.now());
                    let tx = rcx.tx().await.map_err(retry)?;
                    sqlx::query("UPDATE loops.run SET attempt = $2 WHERE id = $1")
                        .bind(run_id)
                        .bind(i32::try_from(retries + 2).unwrap_or(i32::MAX))
                        .execute(&mut **tx)
                        .await
                        .map_err(retry)?;
                    store::append_event(
                        tx,
                        run_id,
                        now,
                        "retry",
                        json!({
                            "step": step,
                            "class": class.as_str(),
                            "attempt": retries + 2,
                            "resume_at": until.to_string(),
                        }),
                    )
                    .await
                    .map_err(retry)?;
                    return Ok(Next::Sleep {
                        until,
                        then: Self::static_step(step),
                    });
                }
                self.end(&mut rcx, Ending::failed(class, message)).await
            }
            other => {
                let class = other.class().unwrap_or(ErrorClass::ExecutorError);
                let message = other.message();
                self.end(&mut rcx, Ending::failed(class, message)).await
            }
        }
    }

    /// When the next attempt may run: 1, 4 and 15 minutes after the failures (or the dependency's
    /// own `retry_after`), never past the next scheduled fire and never a fourth time (D5).
    fn plan_retry(rcx: &RunCx<'_>, retry_after: Option<Duration>) -> Option<Timestamp> {
        let retries = usize::try_from(rcx.step.data().retries).unwrap_or(usize::MAX);
        let minutes = *BACKOFF_MINUTES.get(retries)?;
        let delay = retry_after.map_or(minutes * 60, |d| {
            i64::try_from(d.as_secs()).unwrap_or(i64::MAX)
        });
        let now = rcx.now();
        let until = plus_secs(now, delay);
        let next_fire = rcx
            .triggers
            .iter()
            .filter(|t| t.kind == "cron")
            .filter_map(|t| {
                wrapt_jobs::next_fires(
                    t.cron.as_deref()?,
                    t.timezone.as_deref().unwrap_or("UTC"),
                    now,
                    1,
                )
                .ok()?
                .into_iter()
                .next()
            })
            .min();
        if next_fire.is_some_and(|fire| until >= fire) {
            return None;
        }
        if rcx.deadline_at().is_some_and(|d| until >= d) {
            return None;
        }
        Some(until)
    }

    // ----- finish and abort ------------------------------------------------------------

    async fn finish(&self, cx: &mut StepCx<RunData>) -> Result<Next, StepError> {
        let ctx = cx.ctx().clone();
        let run_id = cx.data().run_id;
        let tx = cx.tx().await?;
        end_run(&self.deps, tx, &ctx, run_id, Ending::Completed)
            .await
            .map_err(retry)?;
        Ok(Next::Complete)
    }

    /// The compensation of a cancelled run: the body's cleanup, then the run ends `cancelled`
    /// (or `timed_out` when the reconciler cancelled it for its wall clock).
    async fn abort(&self, cx: &mut StepCx<RunData>) -> Result<Next, StepError> {
        let ctx = cx.ctx().clone();
        let Some(mut rcx) = RunCx::load(&self.deps, cx).await.map_err(retry)? else {
            return Ok(Next::Complete);
        };
        if rcx.run.is_final() {
            return Ok(Next::Complete);
        }
        self.body.on_abort(&mut rcx).await;
        let ending = if rcx.run.error_class() == Some(ErrorClass::Timeout) {
            Ending::failed(ErrorClass::Timeout, "The run passed its wall clock.")
        } else {
            Ending::Cancelled
        };
        let run_id = rcx.run.id;
        let tx = rcx.tx().await.map_err(retry)?;
        end_run(&self.deps, tx, &ctx, run_id, ending)
            .await
            .map_err(retry)?;
        Ok(Next::Complete)
    }
}
