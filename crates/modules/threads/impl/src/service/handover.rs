//! Handover of a thread to another person (plan D16, THR-FR-62).
//!
//! A recoverable sequence with a barrier. Accepting a thread that has a live sandbox moves the
//! handover to `scrubbing`: the old owner's grant is revoked, the old seat lease goes
//! `releasing` and `scrub_credentials` is queued for the driver. The new owner takes over only
//! when the scrub is confirmed ([`complete_scrubbing`]: the driver's acknowledgement, or the
//! control plane's report that the machine was detached), so the new seat is never delivered
//! earlier. A thread without a live sandbox hands over at once.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::{Visible, can_see};
use wrapt_core::{
    Ctx,
    id::UserId,
    principal::{PrincipalKind, Role},
};
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_identity::UserStatus;
use wrapt_threads_api::{
    DriverCommandKind, HandoverId, Thread, ThreadHandedOverV1, ThreadHandoverDeclinedV1,
    ThreadHandoverRequestedV1, ThreadStatus, ThreadsError,
};

use super::transition::Extra;
use super::{Failure, Service, conflict, invalid, unavailable};
use crate::acl::can_read;
use crate::admission::{LeaseOutcome, LeaseRequest};
use crate::grants::{self, GrantChange};
use crate::lifecycle::Input;
use crate::repo::{self, ThreadRow};
use crate::{SCHEMA, ThreadsDeps};

/// An open handover.
struct Open {
    id: Uuid,
    from_user: Uuid,
    to_user: Uuid,
    phase: String,
}

impl Service {
    async fn open_handover(&self, tx: &mut Tx, thread: Uuid) -> Result<Option<Open>, Failure> {
        let row = sqlx::query(
            "SELECT id, from_user, to_user, phase FROM threads.thread_handover
             WHERE thread_id = $1 AND phase IN ('requested', 'scrubbing') FOR UPDATE",
        )
        .bind(thread)
        .fetch_optional(&mut **tx)
        .await?;
        row.map(|r| {
            Ok::<_, sqlx::Error>(Open {
                id: r.try_get("id")?,
                from_user: r.try_get("from_user")?,
                to_user: r.try_get("to_user")?,
                phase: r.try_get("phase")?,
            })
        })
        .transpose()
        .map_err(Failure::from)
    }

    /// Whether the thread's sandbox holds a VM that carries the old owner's credentials.
    async fn vm_is_live(&self, tx: &mut Tx, row: &ThreadRow) -> Result<bool, Failure> {
        if !matches!(
            row.status,
            ThreadStatus::Provisioning
                | ThreadStatus::Idle
                | ThreadStatus::Running
                | ThreadStatus::Resuming
        ) {
            return Ok(false);
        }
        let state: Option<String> =
            sqlx::query_scalar("SELECT state FROM threads.sandbox WHERE thread_id = $1")
                .bind(row.id)
                .fetch_optional(&mut **tx)
                .await?;
        Ok(state.is_some_and(|s| {
            !matches!(
                s.as_str(),
                "suspended_hot" | "suspended_cold" | "terminated" | "failed"
            )
        }))
    }

    /// Queues a command for the in-VM driver (plan D4). G7 uses the same function for chat
    /// commands.
    pub(crate) async fn enqueue_driver_command(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        thread: Uuid,
        kind: DriverCommandKind,
        payload: &Value,
    ) -> Result<(), Failure> {
        self.insert_command(tx, cx, thread, kind, payload, None)
            .await
    }

    /// Inserts a command of the current generation and wakes the driver; `message` is the `seq` of
    /// the chat message a `send` carries.
    pub(crate) async fn insert_command(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        thread: Uuid,
        kind: DriverCommandKind,
        payload: &Value,
        message: Option<i64>,
    ) -> Result<(), Failure> {
        let generation: Option<i64> =
            sqlx::query_scalar("SELECT generation FROM threads.sandbox WHERE thread_id = $1")
                .bind(thread)
                .fetch_optional(&mut **tx)
                .await?;
        sqlx::query(
            "WITH t AS (UPDATE threads.thread SET last_command_seq = last_command_seq + 1
                        WHERE id = $1 RETURNING last_command_seq)
             INSERT INTO threads.driver_command
                 (thread_id, seq, generation, kind, payload, created_by, created_at, release_leases,
                  message_seq)
             SELECT $1, last_command_seq, $2, $3, $4, $5, $6,
                    CASE WHEN $3 IN ('scrub_credentials', 'stop', 'restart_driver') THEN
                        ARRAY(SELECT id FROM threads.pool_lease
                              WHERE thread_id = $1 AND state = 'releasing')
                    END,
                    $7
             FROM t",
        )
        .bind(thread)
        .bind(generation.unwrap_or(0))
        .bind(kind.as_str())
        .bind(payload)
        .bind(cx.actor().user_id().as_uuid())
        .bind(cx.now())
        .bind(message)
        .execute(&mut **tx)
        .await?;
        // Wake the driver's long poll (delivered when this transaction commits).
        sqlx::query(
            "SELECT pg_notify('threads_driver_commands', s.id) FROM threads.sandbox s WHERE s.thread_id = $1",
        )
        .bind(thread)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    pub(crate) async fn request_handover_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        input: wrapt_threads_api::RequestHandover,
    ) -> Result<Thread, Failure> {
        let (row, caps) = self.locked(tx, cx, key).await?;
        self.writable(cx, &row, None)?;
        if !caps.manages() {
            return Err(ThreadsError::Forbidden.into());
        }
        super::not_a_loop_run(&row)?;
        if row.status.is_terminal() {
            return Err(conflict("The thread has ended; it cannot be handed over.").into());
        }
        if self.open_handover(tx, row.id).await?.is_some() {
            return Err(conflict("A handover is already pending.").into());
        }
        let to = input.to;
        crate::kill::ensure_not_frozen(tx, to.as_uuid()).await?;
        if to.as_uuid() == row.owner_id {
            return Err(invalid("/to", "The thread already belongs to that person.").into());
        }
        self.deps
            .identity
            .user(to)
            .await
            .map_err(unavailable)?
            .filter(|u| u.status == UserStatus::Active && !u.is_system && u.role != Role::Guest)
            .ok_or_else(|| invalid("/to", "That person cannot take the thread over."))?;
        let principal = self
            .deps
            .identity
            .principal_for(to, PrincipalKind::Session)
            .await
            .map_err(unavailable)?
            .ok_or_else(|| invalid("/to", "That person cannot take the thread over."))?;
        if !can_see(&principal, &row.acl()?.resource(row.id), Visible::Content)
            || !can_read(&principal, &row)
        {
            return Err(invalid(
                "/to",
                "That person cannot read the thread yet; add them as a member first.",
            )
            .into());
        }
        // An OpenCode thread runs on `external` API-key accounts: never handed to a person who
        // holds a restricted data class (ADR-0118 decision 5, D11). One on a local
        // model has no such account (OS5d-1 D6).
        if row.agent == wrapt_threads_api::ThreadAgent::Opencode
            && !crate::pool::is_local_model(row.agent, &row.model)
            && super::options::holds_restricted(&principal)
        {
            return Err(invalid("/to", super::options::OPENCODE_RESTRICTED).into());
        }
        let id = HandoverId::new();
        sqlx::query(
            "INSERT INTO threads.thread_handover (id, thread_id, from_user, to_user, requested_by, requested_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $6)",
        )
        .bind(id.as_uuid())
        .bind(row.id)
        .bind(row.owner_id)
        .bind(to.as_uuid())
        .bind(cx.principal().user_id.as_uuid())
        .bind(cx.now())
        .execute(&mut **tx)
        .await?;
        self.emit(
            tx,
            &row,
            "threads.thread.handover_requested",
            &ThreadHandoverRequestedV1 {
                handover_id: id.as_uuid(),
                from_user: row.owner_id,
                to_user: to.as_uuid(),
                title: crate::sweeps::notice_title(&row),
            },
        )
        .await?;
        self.detail(tx, cx, &row).await
    }

    pub(crate) async fn accept_handover_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
    ) -> Result<Thread, Failure> {
        let (mut row, _) = self.locked(tx, cx, key).await?;
        self.writable(cx, &row, None)?;
        let open = self
            .open_handover(tx, row.id)
            .await?
            .ok_or_else(|| conflict("There is no pending handover."))?;
        if open.to_user != cx.principal().user_id.as_uuid() {
            return Err(ThreadsError::Forbidden.into());
        }
        if open.phase != "requested" {
            return Err(conflict("The handover is already in progress.").into());
        }
        crate::kill::lock_user_freeze(tx, open.to_user).await?;
        crate::kill::ensure_not_frozen(tx, open.to_user).await?;
        // The new owner needs an eligible seat (a seat-backed thread) and the thread's class.
        if let Some(provider) = crate::pool::provider_for(row.agent, &row.model)
            && !self
                .deps
                .leases
                .eligible(tx, UserId::from_uuid(open.to_user), provider)
                .await?
        {
            return Err(ThreadsError::NoEligibleSeat.into());
        }
        if !self
            .recipient_may_use_runner(tx, &row, open.to_user)
            .await?
        {
            return Err(ThreadsError::RunnerNotAllowed.into());
        }
        // The new owner's classes come from identity, not from the session that accepts: every
        // class of the thread is needed (plan D5).
        let holds_every_class = self
            .deps
            .identity
            .principal_for(UserId::from_uuid(open.to_user), PrincipalKind::Session)
            .await
            .map_err(super::unavailable)?
            .is_some_and(|p| can_read(&p, &row));
        if !holds_every_class {
            return Err(conflict("The new owner could not read the thread.").into());
        }
        // Classes gained since the request (B1): the same refusal as at the request, and the same
        // exception for a local model (OS5d-1 D6).
        if row.agent == wrapt_threads_api::ThreadAgent::Opencode
            && !crate::pool::is_local_model(row.agent, &row.model)
            && self
                .deps
                .identity
                .principal_for(UserId::from_uuid(open.to_user), PrincipalKind::Session)
                .await
                .map_err(super::unavailable)?
                .is_some_and(|p| super::options::holds_restricted(&p))
        {
            return Err(ThreadsError::NoEligibleSeat.into());
        }
        if self.vm_is_live(tx, &row).await? {
            // Barrier: nothing of the old owner stays reachable, and the new seat waits.
            sqlx::query(
                "UPDATE threads.thread_handover SET phase = 'scrubbing', updated_at = $2 WHERE id = $1",
            )
            .bind(open.id)
            .bind(cx.now())
            .execute(&mut **tx)
            .await?;
            grants::apply(&self.deps, tx, cx, &row, GrantChange::Revoke("handover")).await?;
            self.deps
                .leases
                .release(
                    tx,
                    wrapt_threads_api::ThreadId::from_uuid(row.id),
                    "handover",
                )
                .await?;
            self.enqueue_driver_command(
                tx,
                cx,
                row.id,
                DriverCommandKind::ScrubCredentials,
                &json!({"reason": "handover"}),
            )
            .await?;
            self.detail(tx, cx, &row).await
        } else {
            self.complete(tx, cx, &mut row, &open, false).await?;
            self.detail(tx, cx, &row).await
        }
    }

    /// Whether the thread's pinned (or resolved) runner allows the recipient now (OV4a D3). A
    /// thread whose runner resolves to nothing has no list to fail.
    async fn recipient_may_use_runner(
        &self,
        tx: &mut Tx,
        row: &ThreadRow,
        to: Uuid,
    ) -> Result<bool, Failure> {
        let runner = match crate::admission::target_runner(
            tx,
            &self.deps,
            Some(row.id),
            row.platform_project_id,
        )
        .await
        {
            Ok(name) => name,
            Err(Failure::Error(ThreadsError::RunnerUnconfigured)) => return Ok(true),
            Err(other) => return Err(other),
        };
        crate::admission::runner_allows(tx, &self.deps, &runner, to).await
    }

    pub(crate) async fn decline_handover_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
    ) -> Result<Thread, Failure> {
        let (row, caps) = self.locked(tx, cx, key).await?;
        self.writable(cx, &row, None)?;
        let open = self
            .open_handover(tx, row.id)
            .await?
            .ok_or_else(|| conflict("There is no pending handover."))?;
        let me = cx.principal().user_id.as_uuid();
        if open.to_user != me && !caps.manages() {
            return Err(ThreadsError::Forbidden.into());
        }
        if open.phase != "requested" {
            return Err(conflict("The handover is already in progress.").into());
        }
        let phase = if open.to_user == me {
            "declined"
        } else {
            "cancelled"
        };
        sqlx::query("UPDATE threads.thread_handover SET phase = $2, updated_at = $3 WHERE id = $1")
            .bind(open.id)
            .bind(phase)
            .bind(cx.now())
            .execute(&mut **tx)
            .await?;
        self.emit(
            tx,
            &row,
            "threads.thread.handover_declined",
            &ThreadHandoverDeclinedV1 {
                handover_id: open.id,
                by: me,
            },
        )
        .await?;
        self.detail(tx, cx, &row).await
    }

    /// Phase two: the barrier is gone, the new owner takes over.
    async fn complete(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut ThreadRow,
        open: &Open,
        was_scrubbing: bool,
    ) -> Result<(), Failure> {
        let (from, to) = (open.from_user, open.to_user);
        if was_scrubbing && !self.recipient_may_use_runner(tx, row, to).await? {
            return self.refuse_completion(tx, cx, row, open).await;
        }
        // A freeze that landed while the old credential was scrubbed: the new owner gets no seat
        // and no grant, and the thread is stopped the way a freeze stops a person's threads.
        crate::kill::lock_user_freeze(tx, to).await?;
        let recipient_frozen = crate::kill::is_frozen(tx, to).await?;
        sqlx::query(
            "UPDATE threads.thread_member SET role = 'collaborator' WHERE thread_id = $1 AND user_id = $2",
        )
        .bind(row.id)
        .bind(from)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "INSERT INTO threads.thread_member (thread_id, user_id, role, added_by, added_at)
             VALUES ($1, $2, 'owner', $3, $4)
             ON CONFLICT (thread_id, user_id) DO UPDATE SET role = 'owner'",
        )
        .bind(row.id)
        .bind(to)
        .bind(cx.principal().user_id.as_uuid())
        .bind(cx.now())
        .execute(&mut **tx)
        .await?;
        row.owner_id = to;
        self.recompute_acl(tx, row).await?;
        repo::save(tx, cx, row).await?;
        self.graph_update(tx, row).await?;
        sqlx::query(
            "UPDATE threads.thread_handover SET phase = 'completed', completed_at = $2, updated_at = $2 WHERE id = $1",
        )
        .bind(open.id)
        .bind(cx.now())
        .execute(&mut **tx)
        .await?;
        if was_scrubbing && !recipient_frozen && self.vm_is_live(tx, row).await? {
            // The machine keeps running: the new owner's seat and grant replace the old ones.
            let outcome = self
                .deps
                .leases
                .acquire(
                    tx,
                    &LeaseRequest {
                        thread_id: wrapt_threads_api::ThreadId::from_uuid(row.id),
                        thread_number: row.number,
                        owner: UserId::from_uuid(to),
                        agent: row.agent,
                        provider: crate::pool::provider_for(row.agent, &row.model),
                        kind: row.kind,
                        now: cx.now(),
                        runner: None,
                    },
                )
                .await?;
            match outcome {
                LeaseOutcome::Leased(_) => {
                    grants::apply(&self.deps, tx, cx, row, GrantChange::Issue).await?;
                    self.enqueue_driver_command(
                        tx,
                        cx,
                        row.id,
                        DriverCommandKind::RestartDriver,
                        &json!({"reason": "handover"}),
                    )
                    .await?;
                }
                LeaseOutcome::NoEligibleSeat => {
                    // The seat vanished between acceptance and now: suspend rather than run
                    // without one.
                    let extra = Extra {
                        reason: "handover_no_seat",
                        ..Extra::default()
                    };
                    self.transition(tx, cx, row, Input::SuspendRequested, &extra)
                        .await?;
                }
            }
        }
        self.emit(
            tx,
            row,
            "threads.thread.handed_over",
            &ThreadHandedOverV1 {
                handover_id: open.id,
                from_user: from,
                to_user: to,
            },
        )
        .await?;
        if recipient_frozen {
            crate::kill::stop_scope(self, tx, cx, &crate::kill::Scope::One(row.id), "frozen")
                .await?;
            *row = repo::read_system(tx, repo::Which::Id(row.id), true).await?;
        }
        Ok(())
    }
}

impl Service {
    /// The recipient lost the runner between acceptance and completion: the scrub barrier is
    /// done, so the handover closes as cancelled, the owner is kept and the thread suspends so
    /// the owner can resume it with their own seat. Never an error return: the acknowledgement
    /// that got us here must not be retried into a stuck `scrubbing` phase.
    async fn refuse_completion(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut ThreadRow,
        open: &Open,
    ) -> Result<(), Failure> {
        sqlx::query(
            "UPDATE threads.thread_handover SET phase = 'cancelled', completed_at = $2, updated_at = $2 WHERE id = $1",
        )
        .bind(open.id)
        .bind(cx.now())
        .execute(&mut **tx)
        .await?;
        if self.vm_is_live(tx, row).await? {
            let extra = Extra {
                reason: "handover_runner_not_allowed",
                ..Extra::default()
            };
            self.transition(tx, cx, row, Input::SuspendRequested, &extra)
                .await?;
        }
        self.emit(
            tx,
            row,
            "threads.thread.handover_declined",
            &ThreadHandoverDeclinedV1 {
                handover_id: open.id,
                by: open.to_user,
            },
        )
        .await?;
        Ok(())
    }
}

/// Confirms that the old owner's credentials are gone from the sandbox (the driver's
/// acknowledgement of `scrub_credentials`, or the control plane's detach report) and lets a
/// `scrubbing` handover finish. Idempotent: without a scrubbing handover it does nothing.
///
/// # Errors
/// [`ThreadsError::NotFound`] for an unknown thread, [`ThreadsError::Unavailable`] on a
/// database failure.
pub async fn complete_scrubbing(deps: &ThreadsDeps, key: &str) -> Result<(), ThreadsError> {
    let service = Service::new(deps.clone());
    let cx = Ctx::system("threads.handover", deps.clock.clone());
    let which = repo::parse_key(key).ok_or(ThreadsError::NotFound)?;
    let result = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let service = service.clone();
        let cx = cx.clone();
        Box::pin(async move {
            let mut row = repo::read_system(tx, which, true).await?;
            let Some(open) = service.open_handover(tx, row.id).await? else {
                return Ok::<(), Failure>(());
            };
            if open.phase != "scrubbing" {
                return Ok(());
            }
            // The old owner's credential is confirmed gone: free its seat before the new
            // owner's is leased.
            service
                .deps
                .leases
                .confirm_released(tx, wrapt_threads_api::ThreadId::from_uuid(row.id))
                .await?;
            service.complete(tx, &cx, &mut row, &open, true).await
        })
    })
    .await
    .map_err(ThreadsError::from);
    // The new owner's grant intent is open now: issue it after the commit.
    let _ = crate::grants::settle(deps).await;
    result
}
