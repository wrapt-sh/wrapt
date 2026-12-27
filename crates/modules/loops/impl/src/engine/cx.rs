//! What a run body sees: the pinned version and loop, the run row, the trigger, the run log and
//! the agent context (AG7 D1, D3).

use serde_json::Value;
use tokio_util::sync::CancellationToken;
use wrapt_core::Ctx;
use wrapt_core::id::GrantId;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_jobs::{ActorRejection, StepCx};
use wrapt_loops_api::{LoopDefinition, RunMode, TriggerKind};

use super::access;
use super::body::RunData;
use super::error::RunError;
use super::store::{self, RunRow};
use crate::repo::{self, LoopRow, TriggerRow, VersionRow};
use crate::{LoopsDeps, SCHEMA};

/// The most bytes of a run's structured result.
const MAX_RESULT_BYTES: usize = 16 * 1024;
/// The most bytes of a body's durable scratch state.
const MAX_SCRATCH_BYTES: usize = 64 * 1024;
/// The longest run summary, in characters.
const MAX_SUMMARY: usize = 500;

/// What started the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerContext {
    /// `cron` or `manual`.
    pub kind: TriggerKind,
    /// The trigger's idempotency key: the fire instant of a cron run, `manual:<id>` otherwise.
    pub key: String,
    /// The instant the schedule fired, for a cron run.
    pub fire_at: Option<Timestamp>,
    /// For an event run: the event id, type and subject, no content (CM5 A5).
    pub context: Option<serde_json::Value>,
}

/// One attempt of a body step or of the precondition.
pub struct RunCx<'a> {
    pub(crate) step: &'a mut StepCx<RunData>,
    pub(crate) deps: &'a LoopsDeps,
    pub(crate) loop_row: LoopRow,
    pub(crate) version: VersionRow,
    pub(crate) triggers: Vec<TriggerRow>,
    pub(crate) definition: LoopDefinition,
    pub(crate) run: RunRow,
    run_ref: String,
    trigger: TriggerContext,
    last_successful_run_at: Option<Timestamp>,
    /// The run's definition or frozen tool list asked for Mail and Mail is not enabled now: the
    /// mail writes and tools were taken out of this run (ADR-0115, PL7 Mail).
    mail_dropped: bool,
}

/// Whether a frozen tool entry belongs to Mail (`tool:outreach.draft`, `toolset:outreach-write`).
fn is_mail_entry(entry: &str) -> bool {
    entry
        .strip_prefix("tool:")
        .is_some_and(|t| t.starts_with("outreach."))
        || entry
            .strip_prefix("toolset:")
            .is_some_and(|t| t.starts_with("outreach"))
}

impl std::fmt::Debug for RunCx<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunCx")
            .field("run", &self.run_ref)
            .finish_non_exhaustive()
    }
}

impl<'a> RunCx<'a> {
    pub(crate) fn new(
        deps: &'a LoopsDeps,
        step: &'a mut StepCx<RunData>,
        loop_row: LoopRow,
        version: VersionRow,
        triggers: Vec<TriggerRow>,
        run: RunRow,
        last_successful_run_at: Option<Timestamp>,
    ) -> Result<Self, RunError> {
        let mut version = version;
        let mut definition = version
            .definition(&triggers)
            .map_err(|_| RunError::InvalidDefinition("the pinned version cannot be read".into()))?;
        // Mail is an optional plugin: while it is not enabled the run neither writes mail nor is
        // granted its scopes, toolsets or tools; the version itself stays as frozen, so the next
        // run after Mail is enabled drafts again.
        let mut mail_dropped = false;
        if !deps.module_enabled("outreach") {
            let wanted = definition.writes.iter().any(|w| w.starts_with("outreach."))
                || version.allowed_tools.iter().any(|t| is_mail_entry(t));
            if wanted {
                mail_dropped = true;
                definition.writes.retain(|w| !w.starts_with("outreach."));
                version.allowed_tools.retain(|t| !is_mail_entry(t));
            }
        }
        let run_ref = run.reference(&loop_row.key());
        let trigger = TriggerContext {
            kind: run.trigger_kind(),
            fire_at: (run.trigger_kind() == TriggerKind::Cron)
                .then(|| run.trigger_key.parse().ok())
                .flatten(),
            key: run.trigger_key.clone(),
            context: run.trigger_context.clone(),
        };
        Ok(Self {
            step,
            deps,
            loop_row,
            version,
            triggers,
            definition,
            run,
            run_ref,
            trigger,
            last_successful_run_at,
            mail_dropped,
        })
    }

    /// Reads the run, its loop and its pinned version in a short transaction of their own, so a
    /// step that waits on the outside world holds no connection. `None` when the run is gone.
    pub(crate) async fn load(
        deps: &'a LoopsDeps,
        step: &'a mut StepCx<RunData>,
    ) -> Result<Option<RunCx<'a>>, RunError> {
        let run_id = step.data().run_id;
        let mut tx = Tx::begin(&deps.db, SCHEMA, step.ctx())
            .await
            .map_err(RunError::store)?;
        let Some(run) = store::run_by_id(&mut tx, run_id, false).await? else {
            tx.rollback().await.map_err(RunError::store)?;
            return Ok(None);
        };
        let loop_row = repo::reload(&mut tx, run.loop_id)
            .await
            .map_err(RunError::store)?;
        let version = repo::version_by_id(&mut tx, run.loop_version_id)
            .await
            .map_err(RunError::store)?;
        let triggers = repo::triggers_of(&mut tx, version.id)
            .await
            .map_err(RunError::store)?;
        let last = store::last_successful_run_at(&mut tx, run.loop_id).await?;
        tx.rollback().await.map_err(RunError::store)?;
        Self::new(deps, step, loop_row, version, triggers, run, last).map(Some)
    }

    // ----- what the run is -------------------------------------------------------------

    /// The run's reference, `L-3/run-42`.
    #[must_use]
    pub fn run_ref(&self) -> &str {
        &self.run_ref
    }

    /// The loop's key, `L-3`.
    #[must_use]
    pub fn loop_key(&self) -> String {
        self.loop_row.key()
    }

    /// The run number within the loop.
    #[must_use]
    pub fn run_number(&self) -> i64 {
        self.run.number
    }

    /// `normal` or `test`.
    #[must_use]
    pub fn mode(&self) -> RunMode {
        self.run.mode()
    }

    /// The pinned version number.
    #[must_use]
    pub fn version_number(&self) -> u32 {
        self.version.number()
    }

    /// The pinned version's complete definition (instructions, inputs, reads, limits, ...).
    #[must_use]
    pub fn definition(&self) -> &LoopDefinition {
        &self.definition
    }

    /// The pinned version's frozen tool list.
    #[must_use]
    pub fn allowed_tools(&self) -> &[String] {
        &self.version.allowed_tools
    }

    /// Whether the run asked for Mail while it was not enabled (`mail_unavailable` note).
    #[must_use]
    pub(crate) const fn mail_dropped(&self) -> bool {
        self.mail_dropped
    }

    /// What started the run.
    #[must_use]
    pub fn trigger(&self) -> &TriggerContext {
        &self.trigger
    }

    /// When the loop's last normal run that did its work finished.
    #[must_use]
    pub fn last_successful_run_at(&self) -> Option<Timestamp> {
        self.last_successful_run_at
    }

    /// When the run must be over (set by `prepare`).
    #[must_use]
    pub fn deadline_at(&self) -> Option<Timestamp> {
        self.run.deadline_at
    }

    /// The injected clock.
    #[must_use]
    pub fn clock(&self) -> &std::sync::Arc<dyn wrapt_core::time::Clock> {
        self.step.ctx().clock()
    }

    /// The time on the injected clock.
    #[must_use]
    pub fn now(&self) -> Timestamp {
        self.step.ctx().clock().now()
    }

    /// Fires when the step is cancelled, times out or loses its lease.
    #[must_use]
    pub fn cancelled(&self) -> &CancellationToken {
        self.step.cancelled()
    }

    /// A key that is stable across the retries of this step: `run:step:seq`.
    #[must_use]
    pub fn idempotency_key(&self) -> &str {
        self.step.idempotency_key()
    }

    /// The workflow signal this step was reached through (the sandbox host's report), if any.
    #[must_use]
    pub fn signal(&self) -> Option<&wrapt_jobs::Signal> {
        self.step.signal()
    }

    /// The loop's owner.
    #[must_use]
    pub fn owner(&self) -> wrapt_core::id::UserId {
        wrapt_core::id::UserId::from_uuid(self.loop_row.owner_id)
    }

    /// Records the usage figures of a run that was not measured by the engine (a sandbox
    /// session's seconds and tokens).
    ///
    /// # Errors
    /// [`RunError::Store`].
    pub async fn set_usage(&mut self, usage: &Value) -> Result<(), RunError> {
        let run_id = self.run.id;
        sqlx::query("UPDATE loops.run SET usage = $2 WHERE id = $1")
            .bind(run_id)
            .bind(usage)
            .execute(&mut **self.tx().await?)
            .await?;
        self.run.usage = usage.clone();
        Ok(())
    }

    /// The thread of a sandbox run, once started.
    #[must_use]
    pub fn thread_ref(&self) -> Option<&str> {
        self.run.thread_ref.as_deref()
    }

    // ----- what the body can do --------------------------------------------------------

    /// The step's transaction; it commits with the step's transition.
    ///
    /// # Errors
    /// [`RunError::Store`] when it cannot be opened.
    pub async fn tx(&mut self) -> Result<&mut Tx, RunError> {
        self.step
            .tx()
            .await
            .map_err(|e| RunError::store(e.to_string()))
    }

    /// Appends an entry to the run's log (`run_event`); the payload is bounded at 64 KB.
    ///
    /// # Errors
    /// [`RunError::Store`].
    pub async fn log(&mut self, kind: &str, payload: Value) -> Result<(), RunError> {
        let (run_id, at) = (self.run.id, self.now());
        let tx = self.tx().await?;
        store::append_event(tx, run_id, at, kind, payload).await?;
        Ok(())
    }

    /// Appends an entry to the run's log in a transaction of its own, committed at once, and only
    /// when the log has no entry of that kind yet. For a marker that must survive the step's
    /// transaction being lost (the sandbox's `host.starting`, AG6d D15); call it before the step
    /// writes anything else to the log.
    ///
    /// # Errors
    /// [`RunError::Store`].
    pub async fn log_committed_once(&self, kind: &str, payload: Value) -> Result<(), RunError> {
        let (run_id, at) = (self.run.id, self.now());
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, self.step.ctx())
            .await
            .map_err(RunError::store)?;
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM loops.run_event WHERE run_id = $1 AND kind = $2)",
        )
        .bind(run_id)
        .bind(kind)
        .fetch_one(&mut *tx)
        .await?;
        if !exists {
            store::append_event(&mut tx, run_id, at, kind, payload).await?;
        }
        tx.commit().await.map_err(RunError::store)
    }

    /// The context the run acts with: the live worker grant's principal, built **now** (D3). It
    /// is never cached: the grant, a freeze and the owner's current access are read on every
    /// call, so a call after a revocation fails.
    ///
    /// # Errors
    /// [`RunError::PermissionRevoked`] when the grant is revoked, expired or frozen, the owner is
    /// inactive, or the owner lost something the version declares; [`RunError::Store`] when the
    /// check cannot be made.
    pub async fn agent_cx(&self) -> Result<Ctx, RunError> {
        worker_agent_cx(
            self.deps,
            self.step.ctx(),
            self.run.grant_id.map(GrantId::from_uuid),
            &self.definition,
        )
        .await
    }

    /// The body's durable state, as an earlier step left it (`null` before any).
    #[must_use]
    pub fn scratch(&self) -> &Value {
        &self.step.data().scratch
    }

    /// Replaces the body's durable state; it is recorded with the step's transition, so a step
    /// that fails leaves the previous state. Keys and counts only (D15): at most 64 KiB.
    ///
    /// # Errors
    /// [`RunError::LimitExceeded`] for a larger value.
    pub fn set_scratch(&mut self, value: Value) -> Result<(), RunError> {
        if value.to_string().len() > MAX_SCRATCH_BYTES {
            return Err(RunError::LimitExceeded(
                "the run's working state is larger than 64 KB".to_owned(),
            ));
        }
        self.step.data_mut().scratch = value;
        Ok(())
    }

    /// Records the thread of a sandbox run.
    ///
    /// # Errors
    /// [`RunError::Store`].
    pub async fn set_thread_ref(&mut self, thread_ref: &str) -> Result<(), RunError> {
        let run_id = self.run.id;
        sqlx::query("UPDATE loops.run SET thread_ref = $2 WHERE id = $1")
            .bind(run_id)
            .bind(thread_ref)
            .execute(&mut **self.tx().await?)
            .await?;
        self.run.thread_ref = Some(thread_ref.to_owned());
        Ok(())
    }

    /// Sets the run's one-line summary (cut to 500 characters) and structured result (at most
    /// 16 KB). They are run content (D15).
    ///
    /// # Errors
    /// [`RunError::LimitExceeded`] for a larger result; [`RunError::Store`].
    pub async fn set_report(
        &mut self,
        summary: &str,
        result: Option<&Value>,
    ) -> Result<(), RunError> {
        if let Some(result) = result
            && result.to_string().len() > MAX_RESULT_BYTES
        {
            return Err(RunError::LimitExceeded(
                "the result is larger than 16 KB".to_owned(),
            ));
        }
        let summary: String = summary.chars().take(MAX_SUMMARY).collect();
        let run_id = self.run.id;
        sqlx::query("UPDATE loops.run SET summary = $2, result = $3 WHERE id = $1")
            .bind(run_id)
            .bind(&summary)
            .bind(result)
            .execute(&mut **self.tx().await?)
            .await?;
        self.run.summary = Some(summary);
        self.run.result = result.cloned();
        Ok(())
    }
}

/// Builds the run's agent context from the live worker grant (D3). Shared by [`RunCx::agent_cx`]
/// and the agent class's toolbelt, which calls it before **every** tool dispatch.
///
/// # Errors
/// As [`RunCx::agent_cx`].
pub(crate) async fn worker_agent_cx(
    deps: &LoopsDeps,
    system: &Ctx,
    grant: Option<GrantId>,
    definition: &LoopDefinition,
) -> Result<Ctx, RunError> {
    let Some(grant) = grant else {
        return Err(RunError::PermissionRevoked(
            "the run holds no grant".to_owned(),
        ));
    };
    let ctx =
        deps.identity
            .worker_context(system, grant)
            .await
            .map_err(|rejection| match rejection {
                ActorRejection::GrantRevoked => {
                    RunError::PermissionRevoked("the run's grant was revoked".to_owned())
                }
                ActorRejection::Inactive => {
                    RunError::PermissionRevoked("the owner is no longer active".to_owned())
                }
                ActorRejection::Unavailable(message) => RunError::store(message),
            })?;
    if let Some(lost) = access::gap(ctx.principal(), definition) {
        return Err(RunError::PermissionRevoked(lost));
    }
    Ok(ctx)
}
