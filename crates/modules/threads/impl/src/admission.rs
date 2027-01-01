//! Admission: the capacity check and the seat-lease seam (plan D3, D6).
//!
//! `admit` runs inside the caller's transaction, serialized on the single row of
//! `threads.capacity_quota` (`FOR UPDATE`), so concurrent admissions cannot both pass the cap
//! check. It checks the VM cap (`max_running`, minus the slots reserved for loop runs when the
//! thread is interactive; idle threads count) and then asks the [`LeaseProvider`] for a seat.
//!
//! The production provider is the seat pool ([`crate::pool::Pool`], group G5). [`NoPool`] admits
//! without a lease row and stays for tests and for processes that have no pool.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_threads_api::{
    BucketProvider, QueueRunner, RunnerState, ThreadAgent, ThreadId, ThreadKind, ThreadsError,
};

use crate::runner::health;
use crate::service::{Failure, unavailable};
use crate::{LOOP_RESERVED, MAX_RUNNING, ThreadsDeps, reserved_slots};

/// What a lease request names.
#[derive(Debug, Clone)]
pub struct LeaseRequest {
    /// The thread that wants a seat.
    pub thread_id: ThreadId,
    /// Its number (`TH-n`).
    pub thread_number: i64,
    /// The person the agent acts for; their own seat is preferred (`seat_first`).
    pub owner: UserId,
    /// The agent.
    pub agent: ThreadAgent,
    /// The provider whose account its agent and model run on ([`crate::pool::provider_for`]).
    /// `None`: a local model, which needs no account and gets an empty grant (OS5d-1 D3).
    pub provider: Option<BucketProvider>,
    /// Interactive threads go before loop runs.
    pub kind: ThreadKind,
    /// The time of the request.
    pub now: Timestamp,
    /// The runner the thread will run on, as admission resolved it. `None` for a thread that is
    /// already pinned (rotation, handover): the pool then reads its sandbox's runner. A Codex
    /// bucket offers more than one slot only on a host runner (ADR-0054, 2026-12-09).
    pub runner: Option<String>,
}

/// A granted seat. A provider that needs no row (the interim [`NoPool`]) leaves both empty.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LeaseGrant {
    /// The `threads.pool_lease` row, if one was written.
    pub lease_id: Option<Uuid>,
    /// The fence of the lease (monotonic, never reused).
    pub fence: Option<i64>,
}

/// The answer to a lease request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseOutcome {
    /// A seat was leased.
    Leased(LeaseGrant),
    /// No bucket is eligible and free: the thread queues.
    NoEligibleSeat,
}

/// The seam between admission and the seat pool (G5). All methods run in the caller's
/// transaction.
#[async_trait]
pub trait LeaseProvider: Send + Sync {
    /// Leases a seat for the thread, or reports that none is eligible.
    async fn acquire(
        &self,
        tx: &mut Tx,
        request: &LeaseRequest,
    ) -> Result<LeaseOutcome, ThreadsError>;
    /// Starts releasing the thread's lease (`active -> releasing`); a no-op without one. The
    /// slot stays occupied until the holder's sandbox confirms the credential is gone.
    async fn release(
        &self,
        tx: &mut Tx,
        thread: ThreadId,
        reason: &str,
    ) -> Result<(), ThreadsError>;
    /// Whether `user` could be leased a seat of `provider` right now (the handover check).
    async fn eligible(
        &self,
        tx: &mut Tx,
        user: UserId,
        provider: BucketProvider,
    ) -> Result<bool, ThreadsError>;
    /// Whether any capacity bucket of `provider` could serve `user` at all: the provider matches,
    /// the bucket has a live credential and is not disabled, and the person may use it (its
    /// holder, or a pooled bucket that has an acceptance). A cooling, unhealthy or full bucket
    /// still exists: a loop run queues for it instead of failing (AG6d D2 step 4). A provider
    /// without a pool admits everyone.
    async fn seat_exists(
        &self,
        _tx: &mut Tx,
        _user: UserId,
        _provider: BucketProvider,
    ) -> Result<bool, ThreadsError> {
        Ok(true)
    }
    /// The earliest time a seat may free up, when every eligible bucket is cooling.
    async fn queue_estimate(
        &self,
        tx: &mut Tx,
        provider: BucketProvider,
    ) -> Result<Option<Timestamp>, ThreadsError>;
    /// Why no seat of `provider` can be leased to `user`, for a thread that is queued although the
    /// sandbox cap has room. A provider without a pool cannot say more than "no free seat".
    async fn queue_reason(
        &self,
        _tx: &mut Tx,
        _user: UserId,
        _provider: BucketProvider,
    ) -> Result<wrapt_threads_api::QueueReason, ThreadsError> {
        Ok(wrapt_threads_api::QueueReason::NoFreeSeat)
    }
    /// The holder's sandbox confirmed that the credential is gone (the driver acknowledged
    /// `scrub_credentials` or `stop`, or the control plane reported the machine detached or
    /// terminated): every `releasing` lease of the thread becomes `released` and frees its slot.
    /// Returns how many leases it completed; a provider without leases completes none.
    async fn confirm_released(
        &self,
        _tx: &mut Tx,
        _thread: ThreadId,
    ) -> Result<usize, ThreadsError> {
        Ok(0)
    }
    /// As [`confirm_released`](Self::confirm_released) for exactly the named leases (those a
    /// barrier command was queued to scrub); a newer `releasing` lease keeps its slot.
    async fn confirm_leases_released(
        &self,
        _tx: &mut Tx,
        _thread: ThreadId,
        _leases: &[uuid::Uuid],
    ) -> Result<usize, ThreadsError> {
        Ok(0)
    }
    /// What the start dialog may promise `user` on `provider` and `runner` (`None`: no runner, the
    /// conservative answer): the bucket that would be used and the seat headroom. A provider that
    /// does not know says so.
    async fn preview(
        &self,
        _tx: &mut Tx,
        _user: UserId,
        _provider: BucketProvider,
        _runner: Option<&str>,
    ) -> Result<SeatPreview, ThreadsError> {
        Ok(SeatPreview::Unknown)
    }
    /// Whether `user` has an account of `provider` they may use (OS5b-1 D3): what decides
    /// whether they can start a thread on it at all, as opposed to whether a seat is free now. A
    /// provider without a pool answers [`SeatConnection::Connected`].
    async fn connection(
        &self,
        _tx: &mut Tx,
        _user: UserId,
        _provider: BucketProvider,
    ) -> Result<SeatConnection, ThreadsError> {
        Ok(SeatConnection::Connected)
    }
}

/// Whether a person has an account of a provider (OS5b-1 D3), over the buckets they may use (their
/// own personal or `org_seat` bucket, or a pooled one, accepted or not) that have a live
/// credential and are not removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeatConnection {
    /// At least one is `ok` or `cooling`: a thread starts, or queues until one frees up.
    Connected,
    /// None is, but at least one is `unhealthy`: the provider refused its sign-in.
    SignInExpired,
    /// None, or only `disabled` or `draining` ones.
    NotConnected,
}

/// What a seat provider tells the start dialog (THR-FR-124).
#[derive(Debug, Clone, PartialEq)]
pub enum SeatPreview {
    /// The provider cannot say (no pool): the dialog shows no capacity line.
    Unknown,
    /// A seat is free: this bucket would be used and this many slots are free for the person.
    Free {
        /// The bucket label.
        bucket: String,
        /// Free seat slots across the buckets the person may use.
        free_slots: i64,
        /// Five-hour window use of that bucket in percent, where reported and current.
        five_hour_pct: Option<f64>,
        /// Weekly window use of that bucket in percent, where reported and current.
        weekly_pct: Option<f64>,
    },
    /// No eligible bucket has a free slot: the thread would queue.
    None,
}

/// The provider that admits everyone without a lease row (tests, processes without a pool).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoPool;

#[async_trait]
impl LeaseProvider for NoPool {
    async fn acquire(
        &self,
        _tx: &mut Tx,
        _request: &LeaseRequest,
    ) -> Result<LeaseOutcome, ThreadsError> {
        Ok(LeaseOutcome::Leased(LeaseGrant::default()))
    }
    async fn release(
        &self,
        _tx: &mut Tx,
        _thread: ThreadId,
        _reason: &str,
    ) -> Result<(), ThreadsError> {
        Ok(())
    }
    async fn eligible(
        &self,
        _tx: &mut Tx,
        _user: UserId,
        _provider: BucketProvider,
    ) -> Result<bool, ThreadsError> {
        Ok(true)
    }
    async fn queue_estimate(
        &self,
        _tx: &mut Tx,
        _provider: BucketProvider,
    ) -> Result<Option<Timestamp>, ThreadsError> {
        Ok(None)
    }
}

/// The default provider as a trait object.
#[must_use]
pub fn no_pool() -> Arc<dyn LeaseProvider> {
    Arc::new(NoPool)
}

/// The statement behind [`occupancy`] (`$1` the thread to leave out, or NULL). Exposed so the plan
/// test plans the exact text.
#[doc(hidden)]
pub const OCCUPANCY_SQL: &str = "SELECT count(*), count(*) FILTER (WHERE t.kind = 'interactive')
         FROM threads.sandbox s JOIN threads.thread t ON t.id = s.thread_id
         WHERE t.status <> 'queued'
           AND (s.state NOT IN ('suspended_hot', 'suspended_cold', 'terminated', 'failed')
                OR (s.desired_state = 'running' AND t.status IN ('provisioning', 'resuming')))
           AND ($1::uuid IS NULL OR t.id <> $1)";

/// How many slots are occupied right now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Occupancy {
    /// All sandboxes that hold or are about to hold a VM.
    pub total: i64,
    /// Of those, the ones of interactive threads.
    pub interactive: i64,
}

/// Slots that hold or are about to hold a VM: every non-queued thread whose sandbox has not
/// reported `suspended_hot`, `suspended_cold`, `terminated` or `failed`, and every admitted
/// `provisioning` or `resuming` thread (desired `running`) whatever its sandbox last reported,
/// so a resume holds its slot before the control plane's report arrives. Idle threads count.
/// `except` leaves one thread out (the one being admitted).
///
/// # Errors
/// [`ThreadsError::Unavailable`] on a database failure.
pub async fn occupancy(tx: &mut Tx, except: Option<Uuid>) -> Result<Occupancy, ThreadsError> {
    let (total, interactive): (i64, i64) = sqlx::query_as(OCCUPANCY_SQL)
        .bind(except)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
    Ok(Occupancy { total, interactive })
}

/// What admission decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admission {
    /// There is a slot and a seat.
    Admitted(LeaseGrant),
    /// There is no slot (`max_running` reached or the interactive share used up).
    NoSlot,
    /// There is a slot but no eligible seat.
    NoSeat,
    /// The thread's runner has no live lease (OV4a): it waits, and no seat is leased.
    RunnerOffline {
        /// The runner profile.
        runner: String,
        /// When its lease was last renewed; `None` when it never was.
        last_seen: Option<Timestamp>,
    },
    /// The thread's runner does not allow its owner now (OV4a): it waits, and no seat is
    /// leased.
    RunnerNotAllowed {
        /// The runner profile.
        runner: String,
    },
    /// The thread's runner is running as many threads as it announced it can (OV4a): it waits,
    /// and no seat is leased.
    RunnerBusy {
        /// The runner profile.
        runner: String,
        /// Threads running on it now.
        running: i64,
        /// The `max_running` it announced.
        max: u32,
    },
    /// The runner a not-yet-pinned thread would start on takes no new threads: it is disabled,
    /// draining or retired (OV4e). The thread stays queued and no seat is leased.
    RunnerUnavailable {
        /// The runner profile.
        runner: String,
    },
    /// The thread's model is this computer's own and the runner it would start on is not on this
    /// computer (OS5d-1 D4): a default changed while it waited. The thread stays queued.
    LocalModelElsewhere {
        /// The runner profile.
        runner: String,
    },
}

/// Whether a thread without an account (`provider` is `None`: a local model) would start on a
/// runner that is not this computer (OS5d-1 D4).
async fn local_model_elsewhere(
    tx: &mut Tx,
    provider: Option<BucketProvider>,
    runner: &str,
) -> Result<bool, Failure> {
    use crate::service::catalog::{Place, place_of_runner};
    Ok(provider.is_none() && place_of_runner(tx, runner).await? != Place::Host)
}

/// What the runner gate found (plan D2), before the seat is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RunnerGate {
    /// The runner is live and has room (or announced no cap).
    Open,
    /// No live lease.
    Offline { last_seen: Option<Timestamp> },
    /// Running count at or above the announced cap.
    Busy { running: i64, max: u32 },
}

/// The runner a thread would run on: its pinned `threads.sandbox.runner` when a sandbox row
/// exists, else the profile [`choose`](crate::runner::resolve::choose) names for the thread's
/// requested runner and project, **whether or not it takes new threads** (OV4e): the admission
/// gate answers for a closed runner. Without a thread (the start dialog) the default of the
/// project.
///
/// # Errors
/// `RunnerUnconfigured` when nothing is chosen.
pub(crate) async fn target_runner(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    thread: Option<Uuid>,
    project: Option<Uuid>,
) -> Result<String, Failure> {
    let mut requested: Option<String> = None;
    if let Some(id) = thread {
        let pinned: Option<String> =
            sqlx::query_scalar("SELECT runner FROM threads.sandbox WHERE thread_id = $1")
                .bind(id)
                .fetch_optional(&mut **tx)
                .await?;
        if let Some(runner) = pinned {
            return Ok(runner);
        }
        requested = sqlx::query_scalar("SELECT requested_runner FROM threads.thread WHERE id = $1")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?
            .flatten();
    }
    crate::runner::resolve::choose(tx, deps, requested.as_deref(), project).await
}

/// The state that closes `runner` to a new thread, for a thread with no sandbox row (nothing
/// pinned); `None` when the runner takes new threads, or the thread is pinned (OV4e: a pinned
/// thread is always served by its runner). A profile that does not exist counts as `disabled`.
async fn closed_to_new(
    tx: &mut Tx,
    runner: &str,
    thread: Option<Uuid>,
    now: Timestamp,
) -> Result<Option<RunnerState>, Failure> {
    if let Some(id) = thread {
        let pinned: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM threads.sandbox WHERE thread_id = $1)",
        )
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
        if pinned {
            return Ok(None);
        }
    }
    let Some(profile) = crate::runner::repo::get(tx, runner, false).await? else {
        return Ok(Some(RunnerState::Disabled));
    };
    if profile.open() {
        return Ok(None);
    }
    let lease = health::lease_times(tx, runner).await?;
    Ok(Some(health::state(&profile, lease, 0, now)))
}

/// Whether the runner's `allowed_for` permits `user` now, judged on their current principal
/// (a person who is gone or inactive is not permitted). A runner that does not exist has no
/// list to fail: the liveness gate answers for it.
///
/// # Errors
/// [`ThreadsError::Unavailable`] on a database or identity failure.
pub(crate) async fn runner_allows(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    runner: &str,
    user: Uuid,
) -> Result<bool, Failure> {
    let Some(profile) = crate::runner::repo::get(tx, runner, false).await? else {
        return Ok(true);
    };
    // Only a person the list does not already name needs the role lookup, which is a second
    // connection: the common case (an open runner) stays inside the caller's transaction.
    if profile.allowed_for.permits(user, false) {
        return Ok(true);
    }
    let Some(principal) = crate::view::owner_principal(deps, user).await? else {
        return Ok(false);
    };
    Ok(profile
        .allowed_for
        .permits(user, principal.role == wrapt_core::principal::Role::Admin))
}

/// The runner gate: lease liveness first (whatever `enabled` says), then the running count
/// against the announced `max_running`. `except` leaves the thread being admitted out.
///
/// Who may use the runner is [`runner_allows`], checked before this gate.
pub(crate) async fn runner_gate(
    tx: &mut Tx,
    runner: &str,
    except: Option<Uuid>,
    now: Timestamp,
) -> Result<RunnerGate, Failure> {
    let lease = health::lease_times(tx, runner).await?;
    let (live, last_seen) = health::liveness(lease, now);
    if !live {
        return Ok(RunnerGate::Offline { last_seen });
    }
    let max = crate::runner::repo::get(tx, runner, false)
        .await?
        .and_then(|p| health::announced_max(&p.capabilities));
    if let Some(max) = max {
        let running = health::running_on(tx, runner, except).await?;
        if running >= i64::from(max) {
            return Ok(RunnerGate::Busy { running, max });
        }
    }
    Ok(RunnerGate::Open)
}

/// Decides whether the thread gets a slot and a seat now. Locks `threads.capacity_quota`, so
/// call it late in the transaction. The order is: the instance cap, the runner gate, the seat
/// lease, so a thread that waits for its runner holds no seat.
///
/// `project` is the thread's platform project (for resolving its runner).
///
/// # Errors
/// [`ThreadsError::Unavailable`] on a database failure; `RunnerUnconfigured` when the thread's
/// runner cannot be resolved.
pub(crate) async fn admit(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    request: &LeaseRequest,
    project: Option<Uuid>,
) -> Result<Admission, Failure> {
    sqlx::query("SELECT id FROM threads.capacity_quota WHERE id = 1 FOR UPDATE")
        .execute(&mut **tx)
        .await?;
    let max = i64::from(deps.settings.get(&MAX_RUNNING));
    let reserved = i64::from(reserved_slots(
        deps.settings.get(&LOOP_RESERVED),
        deps.settings.get(&MAX_RUNNING),
    ));
    let thread = request.thread_id.as_uuid();
    let occupied = occupancy(tx, Some(thread)).await?;
    let has_slot = match request.kind {
        ThreadKind::Interactive => occupied.total < max && occupied.interactive < max - reserved,
        ThreadKind::LoopRun => occupied.total < max,
    };
    if !has_slot {
        return Ok(Admission::NoSlot);
    }
    let runner = target_runner(tx, deps, Some(thread), project).await?;
    if local_model_elsewhere(tx, request.provider, &runner).await? {
        return Ok(Admission::LocalModelElsewhere { runner });
    }
    if !runner_allows(tx, deps, &runner, request.owner.as_uuid()).await? {
        return Ok(Admission::RunnerNotAllowed { runner });
    }
    if closed_to_new(tx, &runner, Some(thread), request.now)
        .await?
        .is_some()
    {
        return Ok(Admission::RunnerUnavailable { runner });
    }
    match runner_gate(tx, &runner, Some(thread), request.now).await? {
        RunnerGate::Open => {}
        RunnerGate::Offline { last_seen } => {
            return Ok(Admission::RunnerOffline { runner, last_seen });
        }
        RunnerGate::Busy { running, max } => {
            return Ok(Admission::RunnerBusy {
                runner,
                running,
                max,
            });
        }
    }
    let request = LeaseRequest {
        runner: Some(runner.clone()),
        ..request.clone()
    };
    match deps.leases.acquire(tx, &request).await? {
        LeaseOutcome::Leased(grant) => {
            remember_checked_runner(tx, thread, &runner).await?;
            Ok(Admission::Admitted(grant))
        }
        LeaseOutcome::NoEligibleSeat => Ok(Admission::NoSeat),
    }
}

fn checked_runner_key(thread: Uuid) -> String {
    format!("wrapt.checked_runner.t{}", thread.simple())
}

/// Records, for this transaction only, the runner admission checked for `thread`, so the sandbox
/// insert that follows pins that runner and does not resolve a second time (a default changed
/// in between could name a runner nobody checked).
async fn remember_checked_runner(tx: &mut Tx, thread: Uuid, runner: &str) -> Result<(), Failure> {
    sqlx::query("SELECT set_config($1, $2, true)")
        .bind(checked_runner_key(thread))
        .bind(runner)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The runner admission checked for `thread` earlier in this transaction, if any.
pub(crate) async fn checked_runner(tx: &mut Tx, thread: Uuid) -> Result<Option<String>, Failure> {
    let value: Option<String> = sqlx::query_scalar("SELECT current_setting($1, true)")
        .bind(checked_runner_key(thread))
        .fetch_one(&mut **tx)
        .await?;
    Ok(value.filter(|v| !v.is_empty()))
}

/// Why a queued thread is still queued, from the inputs `admit` uses: the cap check first, then
/// the runner, then the seat pool; and the runner it waits for when that is the reason. `None`
/// for a thread that is not queued.
///
/// # Errors
/// [`ThreadsError::Unavailable`] on a database failure.
pub(crate) async fn queue_reason(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    thread: &crate::repo::ThreadRow,
) -> Result<Option<(wrapt_threads_api::QueueReason, Option<QueueRunner>)>, ThreadsError> {
    use wrapt_threads_api::ThreadStatus;
    if thread.status != ThreadStatus::Queued {
        return Ok(None);
    }
    let owner = UserId::from_uuid(thread.owner_id);
    let runner = match target_runner(tx, deps, Some(thread.id), thread.platform_project_id).await {
        Ok(name) => Some(name),
        // Nothing resolves (a default was removed): the other reasons still apply.
        Err(Failure::Error(ThreadsError::RunnerUnconfigured)) => None,
        Err(other) => return Err(other.into()),
    };
    queue_reason_for(
        tx,
        deps,
        thread.kind,
        owner,
        crate::pool::provider_for(thread.agent, &thread.model),
        Some(thread.id),
        runner.as_deref(),
    )
    .await
    .map(Some)
}

/// Why a thread of `kind` for `owner` on `provider`'s seats and on `runner` would queue now: the cap check
/// first (`except` leaves the thread itself out of the count), then the runner (`local_model_elsewhere`,
/// `runner_not_allowed`, `runner_offline`, then `runner_busy`), then the seat pool. Without a `provider`
/// (a local model) nothing else holds it back, so it waits for its turn (`capacity`). The same function answers for a queued thread
/// ([`queue_reason`]) and for the start dialog's preview, which has no thread.
///
/// # Errors
/// [`ThreadsError::Unavailable`] on a database failure.
pub(crate) async fn queue_reason_for(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    kind: ThreadKind,
    owner: UserId,
    provider: Option<BucketProvider>,
    except: Option<Uuid>,
    runner: Option<&str>,
) -> Result<(wrapt_threads_api::QueueReason, Option<QueueRunner>), ThreadsError> {
    use wrapt_threads_api::QueueReason;
    let max = i64::from(deps.settings.get(&MAX_RUNNING));
    let reserved = i64::from(reserved_slots(
        deps.settings.get(&LOOP_RESERVED),
        deps.settings.get(&MAX_RUNNING),
    ));
    let occupied = occupancy(tx, except).await?;
    let has_slot = match kind {
        ThreadKind::Interactive => occupied.total < max && occupied.interactive < max - reserved,
        ThreadKind::LoopRun => occupied.total < max,
    };
    if !has_slot {
        return Ok((QueueReason::Capacity, None));
    }
    if let Some(runner) = runner {
        let now = wrapt_core::time::Clock::now(deps.clock.as_ref());
        if local_model_elsewhere(tx, provider, runner)
            .await
            .map_err(ThreadsError::from)?
        {
            let named = named_runner(tx, runner, except, now, None).await?;
            return Ok((QueueReason::LocalModelElsewhere, Some(named)));
        }
        if !runner_allows(tx, deps, runner, owner.as_uuid())
            .await
            .map_err(ThreadsError::from)?
        {
            let named = named_runner(tx, runner, except, now, None).await?;
            return Ok((QueueReason::RunnerNotAllowed, Some(named)));
        }
        if closed_to_new(tx, runner, except, now)
            .await
            .map_err(ThreadsError::from)?
            .is_some()
        {
            let named = named_runner(tx, runner, except, now, None).await?;
            return Ok((QueueReason::RunnerUnavailable, Some(named)));
        }
        let gate = runner_gate(tx, runner, except, now)
            .await
            .map_err(ThreadsError::from)?;
        match gate {
            RunnerGate::Open => {}
            RunnerGate::Offline { .. } => {
                let named = named_runner(tx, runner, except, now, None).await?;
                return Ok((QueueReason::RunnerOffline, Some(named)));
            }
            RunnerGate::Busy { max, .. } => {
                let named = named_runner(tx, runner, except, now, Some(max)).await?;
                return Ok((QueueReason::RunnerBusy, Some(named)));
            }
        }
    }
    let reason = match provider {
        Some(provider) => deps.leases.queue_reason(tx, owner, provider).await?,
        None => QueueReason::Capacity,
    };
    Ok((reason, None))
}

/// The runner a waiting thread is told about: its running count, the announced cap (`max_running`
/// when the reason is `runner_busy`, else `None`), when it was last seen and its state (OV4e).
pub(crate) async fn named_runner(
    tx: &mut Tx,
    runner: &str,
    except: Option<Uuid>,
    now: Timestamp,
    max_running: Option<u32>,
) -> Result<QueueRunner, ThreadsError> {
    let running = health::running_on(tx, runner, except)
        .await
        .map_err(ThreadsError::from)?;
    let lease = health::lease_times(tx, runner)
        .await
        .map_err(ThreadsError::from)?;
    let profile = crate::runner::repo::get(tx, runner, false)
        .await
        .map_err(ThreadsError::from)?;
    let state = match &profile {
        Some(p) => health::state(p, lease, running, now),
        None => RunnerState::Disabled,
    };
    Ok(QueueRunner {
        name: runner.to_owned(),
        running,
        max_running,
        last_seen: lease.map(|l| l.renewed_at),
        starting_until: lease.and_then(|l| l.starting_until(now)),
        state: Some(state),
    })
}
