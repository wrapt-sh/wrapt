//! Suspend, resume, finish, retry and stop (plan D2, D11, D13).

use serde_json::json;
use uuid::Uuid;
use wrapt_core::{Ctx, Version};
use wrapt_db::Tx;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, audit};
use wrapt_threads_api::{
    FinishThread, Thread, ThreadFinishedV1, ThreadResumedV1, ThreadStatus, ThreadSuspendedV1,
    ThreadsError,
};

use super::transition::Extra;
use super::{Failure, Service, invalid};
use crate::admission::Admission;
use crate::lifecycle::Input;
use crate::repo::ThreadRow;

impl Service {
    pub(crate) async fn suspend_in(
        &self,
        tx: &mut Tx,
        cx: &wrapt_core::Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Thread, Failure> {
        let (mut row, caps) = self.locked(tx, cx, key).await?;
        self.writable(cx, &row, expected)?;
        if !caps.drives() {
            return Err(ThreadsError::Forbidden.into());
        }
        let extra = Extra {
            reason: "suspended",
            ..Extra::default()
        };
        let applied = self
            .transition(tx, cx, &mut row, Input::SuspendRequested, &extra)
            .await?;
        if applied.changed {
            self.emit(
                tx,
                &row,
                "threads.thread.suspended",
                &ThreadSuspendedV1 {
                    by: Some(cx.principal().user_id.as_uuid()),
                    reason: "requested".into(),
                    admins: Vec::new(),
                    title: None,
                },
            )
            .await?;
        }
        self.detail(tx, cx, &row).await
    }

    pub(crate) async fn resume_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Thread, Failure> {
        let (mut row, caps) = self.locked(tx, cx, key).await?;
        self.writable(cx, &row, expected)?;
        if !caps.drives() {
            return Err(ThreadsError::Forbidden.into());
        }
        super::not_a_loop_run(&row)?;
        let extra = Extra {
            reason: "resumed",
            ..Extra::default()
        };
        if row.status == ThreadStatus::Suspended {
            self.resume_suspended(tx, cx, &mut row, cx.principal().user_id.as_uuid())
                .await?;
        } else if row.status == ThreadStatus::Done && self.kept_workspace(tx, row.id).await? {
            // Reopen a finished thread that kept its workspace (a runner without snapshots).
            crate::kill::ensure_not_frozen(tx, row.owner_id).await?;
            match self.admit_row(tx, cx, &row).await? {
                Admission::Admitted(_) => {
                    self.reopen(tx, cx, &mut row, &extra).await?;
                    self.emit(
                        tx,
                        &row,
                        "threads.thread.resumed",
                        &ThreadResumedV1 {
                            by: cx.principal().user_id.as_uuid(),
                        },
                    )
                    .await?;
                }
                Admission::NoSlot
                | Admission::NoSeat
                | Admission::RunnerOffline { .. }
                | Admission::RunnerNotAllowed { .. }
                | Admission::RunnerBusy { .. }
                | Admission::RunnerUnavailable { .. }
                | Admission::LocalModelElsewhere { .. } => {
                    return Err(super::conflict(
                        "No sandbox slot is free to reopen the thread right now; try again shortly.",
                    )
                    .into());
                }
            }
        } else {
            self.transition(tx, cx, &mut row, Input::ResumeRequested, &extra)
                .await?;
        }
        self.detail(tx, cx, &row).await
    }

    /// Resumes a suspended thread through admission, or queues it, as `by` asked.
    pub(crate) async fn resume_suspended(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut ThreadRow,
        by: Uuid,
    ) -> Result<(), Failure> {
        let extra = Extra {
            reason: "resumed",
            ..Extra::default()
        };
        crate::kill::ensure_not_frozen(tx, row.owner_id).await?;
        match self.admit_row(tx, cx, row).await? {
            Admission::Admitted(_) => {
                let applied = self
                    .transition(tx, cx, row, Input::ResumeRequested, &extra)
                    .await?;
                if applied.changed {
                    self.emit(tx, row, "threads.thread.resumed", &ThreadResumedV1 { by })
                        .await?;
                }
            }
            Admission::NoSlot
            | Admission::NoSeat
            | Admission::RunnerOffline { .. }
            | Admission::RunnerNotAllowed { .. }
            | Admission::RunnerBusy { .. }
            | Admission::RunnerUnavailable { .. }
            | Admission::LocalModelElsewhere { .. } => {
                self.transition(tx, cx, row, Input::ResumeQueued, &extra)
                    .await?;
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

    pub(crate) async fn finish_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        input: FinishThread,
        expected: Option<Version>,
    ) -> Result<Thread, Failure> {
        let (mut row, caps) = self.locked(tx, cx, key).await?;
        self.writable(cx, &row, expected)?;
        if !caps.manages() {
            return Err(ThreadsError::Forbidden.into());
        }
        let result = input
            .result
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty());
        if result.is_some_and(|r| r.chars().count() > 2000) {
            return Err(invalid("/result", "The result must be at most 2,000 characters.").into());
        }
        if row.status == ThreadStatus::Done {
            return self.detail(tx, cx, &row).await;
        }
        let dirty: bool = sqlx::query_scalar(
            "SELECT COALESCE((SELECT dirty FROM threads.sandbox WHERE thread_id = $1), false)",
        )
        .bind(row.id)
        .fetch_one(&mut **tx)
        .await?;
        if dirty && !input.force {
            return Err(ThreadsError::UncommittedChanges.into());
        }
        let extra = Extra {
            reason: "finished",
            result: result.map(str::to_owned),
            ..Extra::default()
        };
        let applied = self
            .transition(tx, cx, &mut row, Input::FinishRequested, &extra)
            .await?;
        if applied.changed {
            self.emit(
                tx,
                &row,
                "threads.thread.finished",
                &ThreadFinishedV1 {
                    by: Some(cx.principal().user_id.as_uuid()),
                    has_result: result.is_some(),
                    forced: dirty && input.force,
                },
            )
            .await?;
        }
        self.detail(tx, cx, &row).await
    }

    pub(crate) async fn retry_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Thread, Failure> {
        let (mut row, caps) = self.locked(tx, cx, key).await?;
        self.writable(cx, &row, expected)?;
        if !caps.manages() {
            return Err(ThreadsError::Forbidden.into());
        }
        super::not_a_loop_run(&row)?;
        crate::kill::ensure_not_frozen(tx, row.owner_id).await?;
        let extra = Extra {
            reason: "retried",
            new_attempt: true,
            ..Extra::default()
        };
        self.transition(tx, cx, &mut row, Input::RetryRequested, &extra)
            .await?;
        // Same key, new attempt: admit it again now, or it waits in the queue.
        self.admit_or_queue(tx, cx, &mut row, &extra).await?;
        self.detail(tx, cx, &row).await
    }

    pub(crate) async fn stop_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Thread, Failure> {
        let (mut row, caps) = self.locked(tx, cx, key).await?;
        self.writable(cx, &row, expected)?;
        if !caps.manages() {
            return Err(ThreadsError::Forbidden.into());
        }
        let extra = Extra {
            reason: "stopped",
            ..Extra::default()
        };
        let applied = self
            .transition(tx, cx, &mut row, Input::StopRequested, &extra)
            .await?;
        if applied.changed {
            self.emit(
                tx,
                &row,
                "threads.thread.suspended",
                &ThreadSuspendedV1 {
                    by: Some(cx.principal().user_id.as_uuid()),
                    reason: "stopped".into(),
                    admins: Vec::new(),
                    title: None,
                },
            )
            .await?;
        }
        // The kill switch is audited whether or not there was anything left to stop.
        audit::record(
            tx,
            AuditDraft::new(
                AuditCategory::Security,
                "threads.stopped",
                AuditOutcome::Success,
            )
            .subject(row.key().parse().map_err(super::unavailable)?, row.id)
            .details(json!({"status": row.status.as_str()})),
        )
        .await?;
        self.detail(tx, cx, &row).await
    }
}
