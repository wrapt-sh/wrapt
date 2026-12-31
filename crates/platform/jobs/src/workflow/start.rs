//! Caller-transaction workflow starts and definition-independent job insertion (SV9 D8, D14).

use std::any::TypeId;

use serde::Serialize;
use serde_json::{Value, json};
use wrapt_core::Actor;
use wrapt_core::id::CorrelationId;
use wrapt_core::principal::SYSTEM_USER_ID;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use super::engine::{DEADLINE_SPEC, SIGNAL_SPEC};
use super::transition::ResolvedJob;
use super::{RunId, SignalId, StartOptions, Workflow};
use crate::enqueue::{DEFAULT_PRIORITY, MAX_ARGS_BYTES};
use crate::wake::JobNotifier;
use crate::{JobId, Jobs, JobsError};

/// The workflow operations of a borrowed [`Jobs`] handle.
#[derive(Debug, Clone, Copy)]
pub struct Workflows<'a> {
    pub(crate) jobs: &'a Jobs,
}

impl Workflows<'_> {
    /// Inserts a durable signal and its delivery job atomically with the caller's writes.
    /// Any module's transaction may signal a run, with insert-only workflow grants.
    /// An unknown run leaves the caller's transaction usable.
    ///
    /// # Errors
    /// [`JobsError::Invalid`] for a malformed name or payload over 64 KiB;
    /// [`JobsError::NotFound`] for an unknown run; [`JobsError::NoActor`]; an unregistered
    /// delivery kind or a database error.
    pub async fn signal(
        &self,
        tx: &mut Tx,
        run_id: RunId,
        name: &str,
        payload: &impl Serialize,
    ) -> Result<SignalId, JobsError> {
        if name.is_empty()
            || name.len() > 100
            || !name.split('.').all(|part| {
                let mut bytes = part.bytes();
                bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
                    && bytes.all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'
                    })
            })
        {
            return Err(JobsError::Invalid("signal name is invalid".into()));
        }
        let payload = serde_json::to_value(payload)
            .map_err(|_| JobsError::Invalid("signal payload cannot be serialised".into()))?;
        if serde_json::to_vec(&payload)
            .map_err(|_| JobsError::Invalid("signal payload cannot be serialised".into()))?
            .len()
            > MAX_ARGS_BYTES
        {
            return Err(JobsError::Invalid(
                "signal payload exceeds the byte limit".into(),
            ));
        }
        let actor = serde_json::to_value(tx.actor().ok_or(JobsError::NoActor)?)
            .map_err(|_| JobsError::Invalid("the actor cannot be stored".into()))?;
        let correlation_id = tx.correlation_id().ok_or(JobsError::NoActor)?;
        // Validate registration before inserting anything, including on a handle with no workflows.
        self.jobs
            .kind(SIGNAL_SPEC.kind)
            .ok_or_else(|| JobsError::UnknownKind(SIGNAL_SPEC.kind.into()))?;
        let id = SignalId::new();
        let now = self.jobs.clock.now();
        // An unknown run does not abort the caller's domain transaction (D5).
        let kept: bool =
            sqlx::query_scalar("SELECT wrapt_api_v1.workflow_signal_add($1, $2, $3, $4, $5, $6)")
                .bind(id.as_uuid())
                .bind(run_id.as_uuid())
                .bind(name)
                .bind(payload)
                .bind(actor)
                .bind(now)
                .fetch_one(&mut **tx)
                .await?;
        if !kept {
            return Err(JobsError::NotFound);
        }
        // Delivery is an engine operation, independent of the signaller's continued validity.
        // It is not the current step, so it keeps no workflow_run_id link (D4-D6).
        insert_job(
            tx,
            &self.jobs.notifier,
            WorkflowJob {
                id: JobId::new(),
                kind: SIGNAL_SPEC.kind,
                queue: SIGNAL_SPEC.queue,
                max_attempts: SIGNAL_SPEC.max_attempts,
                run_at: now,
                run_id: None,
                step: None,
                args: json!({"run_id":run_id,"signal_id":id}),
                actor: engine_actor()?,
                correlation_id,
            },
            now,
        )
        .await?;
        Ok(id)
    }

    /// Inserts a run and its first step job in the caller's transaction, using default options.
    /// A module may start only its own registered workflows.
    ///
    /// # Errors
    /// [`JobsError::Invalid`] for an unregistered workflow, another module's transaction or
    /// data over 64 KiB; [`JobsError::NoActor`]; a database error.
    pub async fn start<W: Workflow>(
        &self,
        tx: &mut Tx,
        subject_ref: &str,
        data: &W::Data,
    ) -> Result<RunId, JobsError> {
        self.start_with::<W>(tx, subject_ref, data, StartOptions::default())
            .await
    }

    /// Inserts a run, its first step job and an optional deadline job atomically with the
    /// caller's domain writes. Opens no transaction and never commits the caller's transaction.
    ///
    /// # Errors
    /// The same errors as [`start`](Self::start).
    pub async fn start_with<W: Workflow>(
        &self,
        tx: &mut Tx,
        subject_ref: &str,
        data: &W::Data,
        options: StartOptions,
    ) -> Result<RunId, JobsError> {
        let entry = self
            .jobs
            .registry
            .workflows
            .get(W::KIND)
            .filter(|entry| entry.type_id == TypeId::of::<W>())
            .ok_or_else(|| {
                JobsError::Invalid(format!("workflow `{}` is not registered", W::KIND))
            })?;
        if *tx.schema() != entry.schema {
            return Err(JobsError::Invalid(format!(
                "workflow `{}` must start in its own schema",
                entry.kind
            )));
        }
        let data = serde_json::to_value(data)
            .map_err(|_| JobsError::Invalid("workflow data cannot be serialised".to_owned()))?;
        let size = serde_json::to_vec(&data)
            .map_err(|_| JobsError::Invalid("workflow data cannot be serialised".to_owned()))?
            .len();
        if size > MAX_ARGS_BYTES {
            return Err(JobsError::Invalid(format!(
                "workflow data exceeds the {MAX_ARGS_BYTES} byte limit"
            )));
        }
        let actor = serde_json::to_value(tx.actor().ok_or(JobsError::NoActor)?)
            .map_err(|_| JobsError::Invalid("the actor cannot be stored".to_owned()))?;
        let correlation_id = tx.correlation_id().ok_or(JobsError::NoActor)?;
        let run_id = RunId::new();
        let job_id = JobId::new();
        let now = self.jobs.clock.now();
        let compensate = entry
            .compensate
            .map(|step| {
                serde_json::to_value(ResolvedJob {
                    step: step.into(),
                    queue: entry.routes.queue(step).into(),
                    max_attempts: entry.routes.max_attempts(step),
                })
            })
            .transpose()
            .map_err(|_| JobsError::Invalid("workflow compensation cannot be encoded".into()))?;
        let run = json!({
            "id": run_id,
            "kind": entry.kind,
            "version": entry.version,
            "subject_ref": subject_ref,
            "step": entry.start,
            "data": data,
            "deadline": options.deadline,
            "job_id": job_id,
            "actor": actor,
            "correlation_id": correlation_id,
            "compensate": compensate,
        });
        sqlx::query("SELECT wrapt_api_v1.workflow_start($1, $2)")
            .bind(run)
            .bind(now)
            .execute(&mut **tx)
            .await?;
        insert_job(
            tx,
            &self.jobs.notifier,
            WorkflowJob {
                id: job_id,
                kind: entry.kind,
                queue: entry.routes.queue(entry.start),
                max_attempts: entry.routes.max_attempts(entry.start),
                run_at: now,
                run_id: Some(run_id),
                step: Some(entry.start),
                args: json!({"run_id": run_id, "seq": 1}),
                actor: actor.clone(),
                correlation_id,
            },
            now,
        )
        .await?;
        if let Some(deadline) = options.deadline {
            insert_job(
                tx,
                &self.jobs.notifier,
                WorkflowJob {
                    id: JobId::new(),
                    kind: DEADLINE_SPEC.kind,
                    queue: DEADLINE_SPEC.queue,
                    max_attempts: DEADLINE_SPEC.max_attempts,
                    run_at: deadline,
                    run_id: Some(run_id),
                    step: None,
                    args: json!({"run_id": run_id}),
                    actor: engine_actor()?,
                    correlation_id,
                },
                now,
            )
            .await?;
        }
        Ok(run_id)
    }
}

/// Fully resolved job values, also usable when replaying a stored transition on an older binary.
pub(crate) struct WorkflowJob<'a> {
    pub(crate) id: JobId,
    pub(crate) kind: &'a str,
    pub(crate) queue: &'a str,
    pub(crate) max_attempts: u32,
    pub(crate) run_at: Timestamp,
    pub(crate) run_id: Option<RunId>,
    pub(crate) step: Option<&'a str>,
    pub(crate) args: Value,
    pub(crate) actor: Value,
    pub(crate) correlation_id: CorrelationId,
}

/// Inserts a workflow job with an explicit queue and attempt limit. Deliberately does not consult
/// the registry: applying committed transitions must work across rolling deploys (SV9 D8).
pub(crate) async fn insert_job(
    tx: &mut Tx,
    notifier: &JobNotifier,
    job: WorkflowJob<'_>,
    now: Timestamp,
) -> Result<(), JobsError> {
    let row = json!({
        "id": job.id,
        "queue": job.queue,
        "kind": job.kind,
        "args": job.args,
        "priority": DEFAULT_PRIORITY,
        "max_attempts": job.max_attempts,
        "run_id": job.run_id,
        "step": job.step,
        "actor": job.actor,
        "correlation_id": job.correlation_id,
    });
    sqlx::query("SELECT wrapt_api_v1.workflow_job_add($1, $2, $3)")
        .bind(row)
        .bind(job.run_at)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    notifier.notify_after_commit(tx, job.queue);
    Ok(())
}

fn engine_actor() -> Result<Value, JobsError> {
    serde_json::to_value(Actor::System {
        user_id: SYSTEM_USER_ID,
        component: "workflows".into(),
    })
    .map_err(|_| JobsError::Invalid("the actor cannot be stored".into()))
}
