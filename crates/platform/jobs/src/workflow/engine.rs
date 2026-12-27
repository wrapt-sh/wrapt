//! Workflow step execution: Begin, the module's atomic commit point, then Apply (SV9 D3).

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::Deserialize;
use tracing::Instrument;
use wrapt_core::time::Timestamp;
use wrapt_db::{DbError, RetryPolicy, Transient, retry_tx};

use super::cx::StepInfo;
use super::transition::{self, Outcome, ResolvedJob, Run};
use super::{Next, RunId, Signal, SignalId, StepCx, Workflow};
use crate::enqueue::MAX_ARGS_BYTES;
use crate::{JobCtx, JobError, JobHandler, JobSpec, JobsError, SCHEMA};

pub(crate) const SIGNAL_SPEC: JobSpec = JobSpec {
    kind: "jobs.workflow_signal",
    queue: "default",
    max_attempts: 20,
    timeout: Duration::from_secs(60),
    critical: false,
};

pub(crate) const DEADLINE_SPEC: JobSpec = JobSpec {
    kind: "jobs.workflow_deadline",
    ..SIGNAL_SPEC
};

pub(crate) struct StepHandler<W> {
    workflow: Arc<W>,
}

impl<W> StepHandler<W> {
    pub(crate) fn new(workflow: Arc<W>) -> Self {
        Self { workflow }
    }
}

impl<W: Workflow> JobHandler for StepHandler<W> {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: StepArgs = cx.args()?;
            let span = tracing::info_span!("workflow.step", workflow.kind = W::KIND,
                workflow.step = tracing::field::Empty, workflow.run_id = %args.run_id,
                workflow.seq = args.seq);
            self.attempt(cx, args).instrument(span).await
        })
    }
}

#[derive(Clone, Copy, Deserialize)]
struct StepArgs {
    run_id: RunId,
    seq: i64,
}

struct Attempt {
    run: Run,
    step: String,
    signal: Option<Signal>,
}

enum Begin {
    Done,
    UnknownRun,
    Ready(Box<Attempt>),
}

// Snooze is an error of Begin so retry_tx rolls its read-only transaction back. Database
// conflicts still use the normal jobs retry policy, without rerunning a step body.
enum BeginError {
    Snooze,
    Jobs(JobsError),
}

impl From<JobsError> for BeginError {
    fn from(error: JobsError) -> Self {
        Self::Jobs(error)
    }
}

impl From<DbError> for BeginError {
    fn from(error: DbError) -> Self {
        Self::Jobs(error.into())
    }
}

impl From<sqlx::Error> for BeginError {
    fn from(error: sqlx::Error) -> Self {
        Self::Jobs(error.into())
    }
}

impl Transient for BeginError {
    fn transient_sqlstate(&self) -> Option<&str> {
        match self {
            Self::Jobs(error) => error.transient_sqlstate(),
            Self::Snooze => None,
        }
    }
}

impl<W: Workflow> StepHandler<W> {
    async fn begin(&self, cx: &JobCtx, args: StepArgs) -> Result<Begin, BeginError> {
        let job_id = cx.job_id();
        let clock = cx.cx().clock().clone();
        let notifier = cx.notifier().clone();
        retry_tx(cx.db(), SCHEMA, cx.cx(), &RetryPolicy::default(), |tx| {
            let (clock, notifier) = (clock.clone(), notifier.clone());
            Box::pin(async move {
                let Some(mut run) = transition::lock_run(tx, args.run_id).await? else {
                    return Ok(Begin::UnknownRun);
                };
                let step =
                    sqlx::query_scalar!("SELECT step FROM jobs.job WHERE id=$1", job_id.as_uuid())
                        .fetch_optional(&mut **tx)
                        .await?
                        .flatten()
                        .unwrap_or_default();
                tracing::Span::current().record("workflow.step", &step);
                let now = clock.now();
                if let Some(record) = transition::record(tx, args.run_id, args.seq).await? {
                    if record.state == "committed" {
                        transition::apply(tx, &notifier, args.run_id, args.seq, now).await?;
                    }
                    return Ok(Begin::Done);
                }
                if run.current_job_id != Some(job_id.as_uuid())
                    || run.seq != args.seq
                    || run.finished_at.is_some()
                {
                    return Ok(Begin::Done);
                }
                if run.version < i64::from(W::MIN_VERSION) {
                    transition::fail_run(tx, &notifier, &run, "unsupported_version", now).await?;
                    return Ok(Begin::Done);
                }
                if !W::STEPS.contains(&step.as_str()) || run.version > i64::from(W::VERSION) {
                    return Err(BeginError::Snooze);
                }
                if run.state != "cancelled" && run.deadline.is_some_and(|deadline| deadline <= now)
                {
                    transition::fail_run(tx, &notifier, &run, "deadline_exceeded", now).await?;
                    return Ok(Begin::Done);
                }
                if run.state == "waiting" {
                    sqlx::query!(
                        "UPDATE jobs.workflow_run SET state='running', step=$2, waiting_for=NULL, \
                         timeout_step=NULL, wake_at=NULL, resume=NULL, updated_at=$3 WHERE id=$1",
                        run.id,
                        step,
                        now,
                    )
                    .execute(&mut **tx)
                    .await?;
                    run.state = "running".into();
                    run.step.clone_from(&step);
                }
                let signal = sqlx::query_as!(
                    Signal,
                    "SELECT name,payload,received_at FROM jobs.workflow_signal \
                     WHERE run_id=$1 AND consumed_seq=$2 ORDER BY received_at,id LIMIT 1",
                    run.id,
                    args.seq,
                )
                .fetch_optional(&mut **tx)
                .await?;
                Ok::<_, BeginError>(Begin::Ready(Box::new(Attempt { run, step, signal })))
            })
        })
        .await
    }

    async fn attempt(&self, cx: &JobCtx, args: StepArgs) -> Result<(), JobError> {
        let attempt = match self.begin(cx, args).await {
            Ok(Begin::Done) => return Ok(()),
            Err(BeginError::Snooze) => return Err(JobError::Snooze(Duration::from_secs(60))),
            Err(BeginError::Jobs(_)) => {
                return Err(JobError::retryable("could not begin workflow step"));
            }
            Ok(Begin::UnknownRun) => {
                return Err(JobError::permanent(
                    "unknown_run",
                    "workflow run does not exist",
                ));
            }
            Ok(Begin::Ready(attempt)) => attempt,
        };
        let data = serde_json::from_value(attempt.run.data.clone())
            .map_err(|_| JobError::permanent("invalid_data", "workflow data cannot be decoded"))?;
        let version = u32::try_from(attempt.run.version)
            .map_err(|_| JobError::permanent("invalid_data", "workflow version is invalid"))?;
        let seq = u64::try_from(args.seq)
            .map_err(|_| JobError::permanent("invalid_args", "workflow sequence is invalid"))?;
        let started_at = cx.cx().now();
        let mut step_cx = StepCx::new(
            cx.db().clone(),
            W::SCHEMA,
            cx.cx().clone(),
            StepInfo {
                run_id: args.run_id,
                kind: attempt.run.kind,
                version,
                subject_ref: attempt.run.subject_ref,
                step: attempt.step.clone(),
                seq,
                attempt: cx.attempt(),
                deadline: attempt.run.deadline,
            },
            data,
            attempt.signal,
            cx.cancelled().clone(),
        );
        // Any error drops the lazy transaction and rolls back all module writes.
        let mut next = self.workflow.step(&attempt.step, &mut step_cx).await?;
        if W::COMPENSATE == Some(attempt.step.as_str())
            && !matches!(next, Next::Complete | Next::Fail(_))
        {
            next = Next::Fail("compensate_must_finish".into());
        }
        let targets = targets(&next);
        if targets.iter().any(|step| !W::STEPS.contains(step)) {
            return Err(JobError::permanent(
                "unknown_step",
                "workflow target is not a declared step",
            ));
        }
        let data = serde_json::to_value(step_cx.data())
            .map_err(|_| JobError::permanent("invalid_data", "workflow data cannot be encoded"))?;
        if serde_json::to_vec(&data)
            .map_err(|_| JobError::permanent("invalid_data", "workflow data cannot be encoded"))?
            .len()
            > MAX_ARGS_BYTES
        {
            return Err(JobError::permanent(
                "data_too_large",
                "workflow data exceeds the byte limit",
            ));
        }
        if cx.cancelled().is_cancelled() {
            return Err(JobError::Cancelled);
        }
        let jobs = targets
            .into_iter()
            .map(|step| ResolvedJob {
                step: step.into(),
                queue: self.workflow.queue(step).into(),
                max_attempts: self.workflow.max_attempts(step),
            })
            .collect();
        let outcome = serde_json::to_value(Outcome {
            next: next.into(),
            data,
            jobs,
        })
        .map_err(|_| JobError::permanent("invalid_data", "workflow outcome cannot be encoded"))?;
        self.commit(cx, args, &mut step_cx, &attempt.step, &outcome, started_at)
            .await?;
        let clock = cx.cx().clock().clone();
        let notifier = cx.notifier().clone();
        retry_tx(cx.db(), SCHEMA, cx.cx(), &RetryPolicy::default(), |tx| {
            let (clock, notifier) = (clock.clone(), notifier.clone());
            Box::pin(async move {
                transition::apply(tx, &notifier, args.run_id, args.seq, clock.now()).await
            })
        })
        .await
        .map_err(|_| JobError::retryable("could not apply workflow step"))
    }

    async fn commit(
        &self,
        cx: &JobCtx,
        args: StepArgs,
        step_cx: &mut StepCx<W::Data>,
        step: &str,
        outcome: &serde_json::Value,
        started_at: Timestamp,
    ) -> Result<(), JobError> {
        let tx = step_cx.tx().await?;
        // This MUST be the final statement before committing the module-role transaction.
        let record = sqlx::query!(
            "INSERT INTO jobs.workflow_step \
             (run_id,seq,step,attempt,state,outcome,job_id,started_at,finished_at) \
             VALUES ($1,$2,$3,$4,'committed',$5,$6,$7,$8)",
            args.run_id.as_uuid(),
            args.seq,
            step,
            i64::from(cx.attempt()),
            outcome,
            cx.job_id().as_uuid(),
            started_at,
            cx.cx().now(),
        )
        .execute(&mut **tx)
        .await;
        let tx = step_cx
            .transaction
            .take()
            .ok_or_else(|| JobError::retryable("workflow step transaction is missing"))?;
        match record {
            Ok(_) => tx
                .commit()
                .await
                .map_err(|_| JobError::retryable("could not commit workflow step")),
            Err(error) => {
                let conflict = error.as_database_error().is_some_and(|error| {
                    error.is_unique_violation() && error.constraint() == Some("workflow_step_pkey")
                });
                tx.rollback()
                    .await
                    .map_err(|_| JobError::retryable("could not roll back workflow step"))?;
                if conflict {
                    Ok(())
                } else {
                    Err(JobError::retryable("could not record workflow step"))
                }
            }
        }
    }
}

fn targets(next: &Next) -> Vec<&'static str> {
    match next {
        Next::Goto(step) | Next::Sleep { then: step, .. } => vec![step],
        Next::Await {
            then, on_timeout, ..
        } => vec![then, on_timeout],
        Next::Complete | Next::Fail(_) => Vec::new(),
    }
}

pub(crate) struct SignalHandler;

#[derive(Clone, Copy, Deserialize)]
struct SignalArgs {
    run_id: RunId,
    signal_id: SignalId,
}

impl JobHandler for SignalHandler {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: SignalArgs = cx.args()?;
            let clock = cx.cx().clock().clone();
            let notifier = cx.notifier().clone();
            retry_tx(cx.db(), SCHEMA, cx.cx(), &RetryPolicy::default(), |tx| {
                let (clock, notifier) = (clock.clone(), notifier.clone());
                Box::pin(async move {
                    transition::deliver_signal(
                        tx,
                        &notifier,
                        args.run_id,
                        args.signal_id,
                        clock.now(),
                    )
                    .await
                })
            })
            .await
            .map_err(|_| JobError::retryable("could not deliver workflow signal"))
        })
    }
}

pub(crate) struct DeadlineHandler;

#[derive(Clone, Copy, Deserialize)]
struct DeadlineArgs {
    run_id: RunId,
}

impl JobHandler for DeadlineHandler {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: DeadlineArgs = cx.args()?;
            let clock = cx.cx().clock().clone();
            let notifier = cx.notifier().clone();
            retry_tx(cx.db(), SCHEMA, cx.cx(), &RetryPolicy::default(), |tx| {
                let (clock, notifier) = (clock.clone(), notifier.clone());
                Box::pin(async move {
                    let Some(run) = transition::lock_run(tx, args.run_id).await? else {
                        return Ok(());
                    };
                    // A cancelled run may still be compensating. Its deadline does not apply.
                    if run.finished_at.is_some() || run.state == "cancelled" {
                        return Ok(());
                    }
                    let now = clock.now();
                    transition::fail_run(tx, &notifier, &run, "deadline_exceeded", now).await
                })
            })
            .await
            .map_err(|_: JobsError| JobError::retryable("could not enforce workflow deadline"))
        })
    }
}
