//! Applying a lifecycle [`Decision`]: status columns, the sandbox's desired state, the seat
//! lease, the grant hook, the graph chip and the status event, in the caller's transaction.

use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_threads_api::{
    SandboxDesiredState, ThreadKind, ThreadStatus, ThreadStatusChangedV1, ThreadsError,
    internal::step_keys, sandbox_id,
};

use super::{Failure, Service, conflict};
use crate::admission::{self, Admission, LeaseRequest};
use crate::grants::{self, GrantChange};
use crate::lifecycle::{self, Decision, Input, Waiting};
use crate::loop_report::{ReportOutcome, request_report};
use crate::repo::{self, ThreadRow};

/// Context a transition needs beyond the decision.
#[derive(Debug, Clone, Default)]
pub(crate) struct Extra {
    /// A short reason stored with a failure.
    pub(crate) failure_detail: Option<String>,
    /// The result line of a finish.
    pub(crate) result: Option<String>,
    /// Why the seat and the grant are let go (stored in lease release reasons and logs).
    pub(crate) reason: &'static str,
    /// A retry starts a new attempt of the sandbox.
    pub(crate) new_attempt: bool,
    /// A state report from the control plane is not a request: the decision's desired state is
    /// not applied (the thread already asked for what the report confirms).
    pub(crate) keep_desired: bool,
    /// The idle rule suspends the thread, not a person: a message that waits resumes it once the
    /// container is down. Any other suspend or stop keeps the thread down.
    pub(crate) messages_wake: bool,
}

/// What a transition did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Applied {
    /// The status before.
    pub(crate) from: ThreadStatus,
    /// Whether a row column changed (the row was saved).
    pub(crate) changed: bool,
}

impl Service {
    /// Feeds `input` to the status machine and applies the decision. A contradictory input is a
    /// `409` that names the status.
    pub(crate) async fn transition(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut ThreadRow,
        input: Input,
        extra: &Extra,
    ) -> Result<Applied, Failure> {
        let from = row.status;
        let before = row.clone();
        let decision = lifecycle::next(from, input).map_err(|e| {
            conflict(&format!(
                "The thread is {}; {} is not allowed.",
                e.status,
                e.input.replace('_', " ")
            ))
        })?;
        self.apply(tx, cx, row, &decision, extra).await?;
        if matches!(input, Input::SuspendRequested | Input::StopRequested) {
            self.set_wakes(tx, row.id, extra.messages_wake).await?;
        }
        let changed = self.finish_apply(tx, cx, row, &before, &decision).await?;
        // The one place every status change of a thread passes: a loop run's ending is reported
        // to Loops from here (AG6d D8). The host's own stop (`loop_run_ended`) is not an ending.
        if changed
            && from != row.status
            && row.kind == ThreadKind::LoopRun
            && let Some(outcome) = ReportOutcome::for_status(
                row.status,
                extra.reason,
                row.failure_class,
                row.failure_detail.as_deref(),
            )
        {
            request_report(&self.deps, tx, row, outcome, cx.now(), None).await?;
        }
        Ok(Applied { from, changed })
    }

    /// Reopens a finished thread whose sandbox kept its workspace (OS4a): applies
    /// [`lifecycle::reopen`] in the caller's transaction.
    pub(crate) async fn reopen(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut ThreadRow,
        extra: &Extra,
    ) -> Result<Applied, Failure> {
        let from = row.status;
        let before = row.clone();
        let decision = lifecycle::reopen();
        self.apply(tx, cx, row, &decision, extra).await?;
        let changed = self.finish_apply(tx, cx, row, &before, &decision).await?;
        Ok(Applied { from, changed })
    }

    /// Whether a finished thread's sandbox still holds its workspace and no purge was asked for.
    pub(crate) async fn kept_workspace(
        &self,
        tx: &mut Tx,
        thread_id: Uuid,
    ) -> Result<bool, Failure> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM threads.sandbox
             WHERE thread_id = $1 AND desired_state = 'finished' AND state = 'terminated'
               AND workspace_ref IS NOT NULL)",
        )
        .bind(thread_id)
        .fetch_one(&mut **tx)
        .await?)
    }

    /// Row-column changes and side effects of a decision.
    async fn apply(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut ThreadRow,
        d: &Decision,
        extra: &Extra,
    ) -> Result<(), Failure> {
        let now = cx.now();
        row.status = d.status;
        match d.waiting {
            Waiting::Keep => {}
            Waiting::Clear => row.waiting_reason = None,
            Waiting::Set(reason) => row.waiting_reason = Some(reason),
        }
        if !matches!(d.status, ThreadStatus::Idle | ThreadStatus::Running) {
            row.waiting_reason = None;
        }
        if let Some(class) = d.failure {
            row.failure_class = Some(class);
            row.failure_detail = extra.failure_detail.clone();
        }
        if d.clear_failure {
            row.failure_class = None;
            row.failure_detail = None;
            row.finished_at = None;
        }
        if d.finished {
            row.finished_at = Some(now);
            if let Some(result) = &extra.result {
                row.result = Some(result.clone());
            }
        }
        row.queue_entered_at = match d.status {
            ThreadStatus::Queued => row.queue_entered_at.or(Some(now)),
            _ => None,
        };
        row.idle_since = match d.status {
            ThreadStatus::Idle => row.idle_since.or(Some(now)),
            _ => None,
        };
        if let Some(desired) = d.desired.filter(|_| !extra.keep_desired) {
            let allocated = self
                .set_desired(tx, row, desired, now, extra.new_attempt)
                .await?;
            // A new generation expired the pending approvals of the old one, and none of the new
            // one exists yet: the row says so, so the response matches the store.
            if allocated.is_some() {
                row.pending_approvals = 0;
            }
            // A thread's first input (a loop run's prompt, or an interactive thread's creating
            // message, E3) waits for the generation this admission allocated; it is
            // queued again for a re-provisioned generation until the agent has taken it.
            if allocated.is_some() && desired == SandboxDesiredState::Running {
                self.enqueue_first_input(tx, cx, row).await?;
            }
        }
        if d.release_lease {
            self.deps
                .leases
                .release(
                    tx,
                    wrapt_threads_api::ThreadId::from_uuid(row.id),
                    extra.reason,
                )
                .await?;
        }
        if d.revoke_grant {
            grants::apply(&self.deps, tx, cx, row, GrantChange::Revoke(extra.reason)).await?;
        }
        if d.issue_grant {
            grants::apply(&self.deps, tx, cx, row, GrantChange::Issue).await?;
        }
        Ok(())
    }

    /// Saves the row when something changed, mirrors the graph chip and emits the status event.
    async fn finish_apply(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut ThreadRow,
        before: &ThreadRow,
        d: &Decision,
    ) -> Result<bool, Failure> {
        let from = before.status;
        let changed = from != row.status
            || d.desired.is_some()
            || before.waiting_reason != row.waiting_reason
            || before.failure_class != row.failure_class
            || before.failure_detail != row.failure_detail
            || before.finished_at != row.finished_at
            || before.result != row.result
            || before.queue_entered_at != row.queue_entered_at
            || before.idle_since != row.idle_since;
        if !changed {
            return Ok(false);
        }
        repo::save(tx, cx, row).await?;
        if from != row.status {
            // When the thread went to sleep: the TTL and the tiering count from here (plan D11).
            if row.status == ThreadStatus::Suspended {
                sqlx::query("UPDATE threads.thread SET suspended_at = $2 WHERE id = $1")
                    .bind(row.id)
                    .bind(cx.now())
                    .execute(&mut **tx)
                    .await?;
            } else if from == ThreadStatus::Suspended {
                sqlx::query("UPDATE threads.thread SET suspended_at = NULL WHERE id = $1")
                    .bind(row.id)
                    .execute(&mut **tx)
                    .await?;
            }
            self.graph_update(tx, row).await?;
            self.emit(
                tx,
                row,
                "threads.thread.status_changed",
                &ThreadStatusChangedV1 {
                    from,
                    to: row.status,
                    waiting_reason: row.waiting_reason,
                    failure_class: row.failure_class,
                },
            )
            .await?;
        }
        Ok(true)
    }

    /// Sets the sandbox's desired state, bumping its generation, and wakes the control plane's
    /// long poll. An unchanged desired state (and no new attempt) changes nothing: no bump, no
    /// notification. A running desired state creates the sandbox row (and the core's own
    /// `reserve_capacity` step) the first time.
    ///
    /// A sandbox that is to run again before the runner reported the end of its suspend becomes
    /// `suspending`, whatever was reported last: the old machine was told to go and its seat is
    /// being released, so the runner ends it first and then starts a new one. A seat still in
    /// release shows that the last report is older than the suspend.
    pub(crate) async fn set_desired(
        &self,
        tx: &mut Tx,
        row: &ThreadRow,
        desired: SandboxDesiredState,
        now: Timestamp,
        new_attempt: bool,
    ) -> Result<Option<i64>, Failure> {
        let id = sandbox_id(u64::try_from(row.number).map_err(super::unavailable)?);
        let generation: Option<i64> = if desired == SandboxDesiredState::Running {
            // The runner is resolved and pinned at the first insert only (ADR-0117 section 5):
            // the ON CONFLICT branch never touches it, so a later change of the project or
            // instance default leaves a sandbox where it is.
            let pinned: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM threads.sandbox WHERE thread_id = $1)",
            )
            .bind(row.id)
            .fetch_one(&mut **tx)
            .await?;
            let checked = if pinned {
                None
            } else {
                crate::admission::checked_runner(tx, row.id).await?
            };
            let runner = if pinned {
                crate::runner::schema::DEFAULT_PROFILE.to_owned()
            } else if let Some(checked) = checked {
                // The runner admission checked in this transaction, not a fresh resolution.
                checked
            } else {
                let requested: Option<String> =
                    sqlx::query_scalar("SELECT requested_runner FROM threads.thread WHERE id = $1")
                        .bind(row.id)
                        .fetch_one(&mut **tx)
                        .await?;
                crate::runner::resolve::resolve(
                    tx,
                    &self.deps,
                    requested.as_deref(),
                    row.platform_project_id,
                )
                .await?
            };
            sqlx::query_scalar(
                "INSERT INTO threads.sandbox
                    (id, thread_id, desired_state, state, generation, attempt, desired_changed_at, created_at, updated_at, runner)
                 VALUES ($1, $2, $3, 'pending', 1, 0, $4, $4, $4, $6)
                 ON CONFLICT (thread_id) DO UPDATE SET
                    desired_state = EXCLUDED.desired_state,
                    generation = threads.sandbox.generation + 1,
                    attempt = CASE WHEN $5 THEN threads.sandbox.attempt + 1 ELSE threads.sandbox.attempt END,
                    state = CASE
                        WHEN $5 THEN 'pending'
                        WHEN threads.sandbox.state IN
                                ('suspended_hot', 'suspended_cold', 'terminated', 'failed')
                             AND NOT EXISTS (SELECT 1 FROM threads.pool_lease l
                                             WHERE l.thread_id = $2 AND l.state = 'releasing')
                        THEN threads.sandbox.state
                        ELSE 'suspending' END,
                    machine = CASE WHEN $5 THEN NULL ELSE threads.sandbox.machine END,
                    address = CASE WHEN $5 THEN NULL ELSE threads.sandbox.address END,
                    desired_changed_at = $4, updated_at = $4
                 WHERE $5 OR threads.sandbox.desired_state <> EXCLUDED.desired_state
                 RETURNING generation",
            )
            .bind(&id)
            .bind(row.id)
            .bind(desired.as_str())
            .bind(now)
            .bind(new_attempt)
            .bind(&runner)
            .fetch_optional(&mut **tx)
            .await?
        } else {
            sqlx::query_scalar(
                "UPDATE threads.sandbox SET desired_state = $2, generation = generation + 1,
                    desired_changed_at = $3, updated_at = $3
                 WHERE thread_id = $1 AND desired_state <> $2 RETURNING generation",
            )
            .bind(row.id)
            .bind(desired.as_str())
            .bind(now)
            .fetch_optional(&mut **tx)
            .await?
        };
        let Some(generation) = generation else {
            return Ok(None);
        };
        self.carry_messages(tx, row, generation, desired, now)
            .await?;
        // The driver that asked is gone with the old generation: its open approvals can never
        // be answered.
        sqlx::query(
            "UPDATE threads.approval SET status = 'expired'
             WHERE thread_id = $1 AND status = 'pending' AND generation <> $2",
        )
        .bind(row.id)
        .bind(generation)
        .execute(&mut **tx)
        .await?;
        // Its subagents are gone with it (TC7): the old driver's end of them is stale and never
        // reaches the projection, so they stop here, or they would read running again once the
        // thread runs in the new generation. Each is announced, at the
        // thread's last event.
        let stopped: Vec<(String, i64)> = sqlx::query_as(
            "UPDATE threads.subagent SET status = 'stopped', finished_at = $2
             WHERE thread_id = $1 AND status = 'running'
             RETURNING tool_use_id, (SELECT last_seq FROM threads.thread WHERE id = $1)",
        )
        .bind(row.id)
        .bind(now)
        .fetch_all(&mut **tx)
        .await?;
        let mut stopped = stopped;
        stopped.sort();
        for (tool_use_id, seq) in stopped {
            self.emit(
                tx,
                row,
                "threads.subagent.finished",
                &wrapt_threads_api::SubagentFinishedV1 {
                    tool_use_id,
                    status: wrapt_threads_api::SubagentEnd::Stopped,
                    seq: u64::try_from(seq).unwrap_or(0),
                },
            )
            .await?;
        }
        if desired == SandboxDesiredState::Running {
            sqlx::query(
                "INSERT INTO threads.provision_step (thread_id, generation, key, state, started_at, finished_at)
                 VALUES ($1, $2, $3, 'done', $4, $4) ON CONFLICT DO NOTHING",
            )
            .bind(row.id)
            .bind(generation)
            .bind(step_keys::RESERVE_CAPACITY)
            .bind(now)
            .execute(&mut **tx)
            .await?;
        }
        sqlx::query("SELECT pg_notify('threads_commands', $1)")
            .bind(&id)
            .execute(&mut **tx)
            .await?;
        Ok(Some(generation))
    }

    /// Asks admission for a slot and a seat for the thread (queued, or suspended and resuming).
    pub(crate) async fn admit_row(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &ThreadRow,
    ) -> Result<Admission, Failure> {
        let request = LeaseRequest {
            thread_id: wrapt_threads_api::ThreadId::from_uuid(row.id),
            thread_number: row.number,
            owner: wrapt_core::id::UserId::from_uuid(row.owner_id),
            agent: row.agent,
            provider: crate::pool::provider_for(row.agent, &row.model),
            kind: row.kind,
            now: cx.now(),
            runner: None,
        };
        admission::admit(tx, &self.deps, &request, row.platform_project_id).await
    }

    /// Whether the sandbox has a workspace to resume (a retry or resume that had queued).
    pub(crate) async fn has_workspace(
        &self,
        tx: &mut Tx,
        thread_id: Uuid,
    ) -> Result<bool, Failure> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM threads.sandbox
             WHERE thread_id = $1 AND (workspace_ref IS NOT NULL OR snapshot_ref IS NOT NULL))",
        )
        .bind(thread_id)
        .fetch_one(&mut **tx)
        .await?)
    }

    /// Admits a queued thread or leaves it queued with a `queued` event. Used on create, retry
    /// and resume; the dispatcher of G5 calls the same function for the waiting queue.
    pub(crate) async fn admit_or_queue(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut ThreadRow,
        extra: &Extra,
    ) -> Result<(), Failure> {
        match self.admit_row(tx, cx, row).await? {
            Admission::Admitted(_) => {
                let resume = self.has_workspace(tx, row.id).await?;
                self.transition(tx, cx, row, Input::Admitted { resume }, extra)
                    .await?;
            }
            Admission::NoSlot
            | Admission::NoSeat
            | Admission::RunnerOffline { .. }
            | Admission::RunnerNotAllowed { .. }
            | Admission::RunnerBusy { .. }
            | Admission::RunnerUnavailable { .. }
            | Admission::LocalModelElsewhere { .. } => {
                let position = crate::view::queue_position(tx, row).await?.unwrap_or(1);
                self.emit(
                    tx,
                    row,
                    "threads.thread.queued",
                    &wrapt_threads_api::ThreadQueuedV1 { position },
                )
                .await?;
            }
        }
        Ok(())
    }
}

/// Maps the transition error of an input that cannot apply, for callers that match on it.
#[allow(dead_code)] // used by the sandbox-report paths of G6
pub(crate) fn contradiction(error: lifecycle::TransitionError) -> ThreadsError {
    conflict(&format!(
        "The thread is {}; {} is not allowed.",
        error.status, error.input
    ))
}
