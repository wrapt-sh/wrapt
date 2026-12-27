//! The seat pool (plan D6, D7; ADR-0054 as decided 2026-10-25: subscription seats, no budgets,
//! no costs, no metering).
//!
//! * [`Pool`] is the production [`LeaseProvider`]: eligibility, choice, fences and the release
//!   barrier, all inside the caller's transaction and serialized on `threads.capacity_quota`.
//! * [`ops`] holds what the internal sandbox API (group G6) and the lifecycle call: seat
//!   delivery, limit reports and rotation, credential write-back, release confirmation.
//! * [`admin`] is the REST service for administrators and members, [`health`] the probe, [`jobs`]
//!   the dispatcher, the uncool job and the release watchdog.
//!
//! A lease goes `active -> releasing -> released`. A `releasing` lease keeps its slot, is not
//! eligible for anything and its credential is not delivered again until the holder's sandbox
//! confirms the credential is gone ([`confirm_released`]).

pub mod account;
pub(crate) mod admin;
pub mod freshness;
pub mod health;
pub mod jobs;
pub(crate) mod ops;
mod payer;

use std::sync::Arc;

use async_trait::async_trait;
use serde::Serialize;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, EventDraft, Events, Subject};
use wrapt_threads_api::{
    BucketProvider, BucketStatusChangedV1, CredentialType, LeaseAcquiredV1, LeaseReleasedV1,
    ThreadAgent, ThreadId, ThreadKind, ThreadsError,
};

use crate::admission::{
    LeaseGrant, LeaseOutcome, LeaseProvider, LeaseRequest, SeatConnection, SeatPreview,
};
use crate::repo::{self, ThreadRow, Which};
use crate::service::unavailable;

pub use ops::{confirm_released, deliver_seat, lease_fence_is_current, report_limit, write_back};

/// How long a lease may stay `releasing` before the watchdog suspends the sandbox (minutes).
pub const RELEASE_WATCHDOG_MINUTES: i64 = 10;
/// How long a bucket cools after a limit hit that names no reset time (seconds).
pub const DEFAULT_COOLING_SECONDS: i64 = 3600;

/// OpenCode's providers that are a model server on the computer Wrapt runs on: no account, no key
/// (OS5d-1 D3). The driver lists the same ones (`LOCAL_PROVIDERS` in `agent-driver/src/catalog.ts`).
pub const LOCAL_PROVIDERS: [&str; 1] = ["ollama"];

/// Why a thread on a local model cannot start, or move, anywhere but a host runner (OS5d-1 D4).
pub(crate) const LOCAL_MODEL_ELSEWHERE: &str =
    "Local models run only for agents in folders on this computer.";

/// Whether the model runs on this computer's own model server (OS5d-1 D3).
#[must_use]
pub fn is_local_model(agent: ThreadAgent, model: &str) -> bool {
    agent == ThreadAgent::Opencode
        && model
            .split_once('/')
            .is_some_and(|(provider, _)| LOCAL_PROVIDERS.contains(&provider))
}

/// The provider whose account a thread's agent and model run on: Claude Code on an Anthropic seat,
/// Codex on an OpenAI seat, OpenCode on the API-key account of its model's vendor (`openai/…` on
/// `openai_api`, every other OpenCode model, `anthropic/…`, on `anthropic_api`; ADR-0118 OS5c-1).
/// `None`: a local model, which needs no account ([`is_local_model`]).
#[must_use]
pub fn provider_for(agent: ThreadAgent, model: &str) -> Option<BucketProvider> {
    match agent {
        ThreadAgent::Claude => Some(BucketProvider::Anthropic),
        ThreadAgent::Codex => Some(BucketProvider::Openai),
        ThreadAgent::Opencode if is_local_model(agent, model) => None,
        ThreadAgent::Opencode if model.starts_with("openai/") => Some(BucketProvider::OpenaiApi),
        ThreadAgent::Opencode => Some(BucketProvider::AnthropicApi),
    }
}

/// The agent a provider's buckets serve.
#[must_use]
pub const fn agent_of(provider: BucketProvider) -> ThreadAgent {
    match provider {
        BucketProvider::Anthropic => ThreadAgent::Claude,
        BucketProvider::Openai => ThreadAgent::Codex,
        BucketProvider::AnthropicApi | BucketProvider::OpenaiApi => ThreadAgent::Opencode,
    }
}

/// The credential type a provider's buckets hold.
#[must_use]
pub const fn credential_type_of(provider: BucketProvider) -> CredentialType {
    match provider {
        BucketProvider::Anthropic => CredentialType::ClaudeOauthToken,
        BucketProvider::Openai => CredentialType::CodexAuthJson,
        BucketProvider::AnthropicApi => CredentialType::AnthropicApiKey,
        BucketProvider::OpenaiApi => CredentialType::OpenaiApiKey,
    }
}

/// Whether the credential type is a pay-per-use API key: a non-seat endpoint with the trust label
/// `external` (ADR-0118 decision 5, D11), which a thread with a restricted data class never uses.
#[must_use]
pub const fn is_api_key(credential: CredentialType) -> bool {
    matches!(
        credential,
        CredentialType::AnthropicApiKey | CredentialType::OpenaiApiKey
    )
}

/// The subject reference of a bucket event. Buckets have no human key, so the subject is the
/// external reference `thread_bucket:<bucket id>` (as identity does for `user:<id>`); it never
/// collides and no key-based consumer tries to resolve it as an entity.
pub(crate) fn bucket_ref(id: Uuid) -> Result<Ref, ThreadsError> {
    ExternalRef::new("thread_bucket", &id.to_string())
        .map(Ref::External)
        .map_err(unavailable)
}

/// Emits an organisation-visible bucket event.
pub(crate) async fn emit_bucket(
    events: &Events,
    tx: &mut Tx,
    bucket_id: Uuid,
    version: wrapt_core::Version,
    kind: &str,
    payload: &impl Serialize,
) -> Result<(), ThreadsError> {
    let subject = Subject {
        reference: bucket_ref(bucket_id)?,
        id: bucket_id,
        version: Some(version),
    };
    let draft = EventDraft::new(kind, subject, payload, AclSnapshot::org()).map_err(unavailable)?;
    events.emit(tx, draft).await.map_err(unavailable)?;
    Ok(())
}

/// Emits a bucket status change.
pub(crate) async fn emit_bucket_status(
    deps: &crate::ThreadsDeps,
    tx: &mut Tx,
    bucket: &BucketRow,
    from: wrapt_threads_api::BucketStatus,
) -> Result<(), ThreadsError> {
    // The Inbox alert for an unhealthy seat goes to each administrator by name (a describer is
    // pure and sees no roles).
    let admins = if bucket.status == wrapt_threads_api::BucketStatus::Unhealthy {
        crate::sweeps::admin_ids(deps).await?
    } else {
        Vec::new()
    };
    emit_bucket(
        &deps.events,
        tx,
        bucket.id,
        bucket.version,
        "threads.bucket.status_changed",
        &BucketStatusChangedV1 {
            bucket_id: bucket.id,
            label: account::public_label(&bucket.label),
            from,
            to: bucket.status,
            cooling_until: bucket.cooling_until,
            admins,
        },
    )
    .await
}

/// A bucket row, without its credential.
#[derive(Debug, Clone)]
pub(crate) struct BucketRow {
    pub(crate) id: Uuid,
    pub(crate) label: String,
    pub(crate) provider: BucketProvider,
    pub(crate) plan: String,
    pub(crate) sharing: wrapt_threads_api::BucketSharing,
    pub(crate) holder_id: Option<Uuid>,
    pub(crate) slots: i64,
    pub(crate) status: wrapt_threads_api::BucketStatus,
    pub(crate) cooling_until: Option<Timestamp>,
    pub(crate) last_error: Option<String>,
    pub(crate) last_checked_at: Option<Timestamp>,
    pub(crate) account_email: Option<String>,
    pub(crate) plan_source: wrapt_threads_api::PlanSource,
    pub(crate) label_auto: bool,
    pub(crate) version: wrapt_core::Version,
}

impl BucketRow {
    pub(crate) const COLUMNS: &'static str = "b.id, b.label, b.provider, b.plan, b.sharing, b.holder_id, b.slots, \
        b.status, b.cooling_until, b.last_error, b.last_checked_at, b.account_email, b.plan_source, \
        b.label_auto, b.version";

    pub(crate) fn from_row(r: &sqlx::postgres::PgRow) -> Result<Self, ThreadsError> {
        fn parse<T: std::str::FromStr>(
            r: &sqlx::postgres::PgRow,
            c: &str,
        ) -> Result<T, ThreadsError> {
            let s: String = r.try_get(c).map_err(unavailable)?;
            s.parse().map_err(|_| unavailable(c))
        }
        Ok(Self {
            id: r.try_get("id").map_err(unavailable)?,
            label: r.try_get("label").map_err(unavailable)?,
            provider: parse(r, "provider")?,
            plan: r.try_get("plan").map_err(unavailable)?,
            sharing: parse(r, "sharing")?,
            holder_id: r.try_get("holder_id").map_err(unavailable)?,
            slots: r.try_get("slots").map_err(unavailable)?,
            status: parse(r, "status")?,
            cooling_until: r.try_get("cooling_until").map_err(unavailable)?,
            last_error: r.try_get("last_error").map_err(unavailable)?,
            last_checked_at: r.try_get("last_checked_at").map_err(unavailable)?,
            account_email: r.try_get("account_email").map_err(unavailable)?,
            plan_source: parse(r, "plan_source")?,
            label_auto: r.try_get("label_auto").map_err(unavailable)?,
            version: r.try_get("version").map_err(unavailable)?,
        })
    }

    /// Reads and locks one bucket.
    pub(crate) async fn lock(tx: &mut Tx, id: Uuid) -> Result<Option<Self>, ThreadsError> {
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {} FROM threads.capacity_bucket b WHERE b.id = $1 AND b.removed_at IS NULL FOR UPDATE",
            Self::COLUMNS
        )))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
        row.as_ref().map(Self::from_row).transpose()
    }
}

/// A lease row with the bucket and credential it names.
#[derive(Debug, Clone)]
pub(crate) struct LeaseRow {
    pub(crate) id: Uuid,
    pub(crate) state: wrapt_threads_api::LeaseState,
    pub(crate) fence: i64,
    pub(crate) bucket_id: Uuid,
    pub(crate) credential_id: Uuid,
}

impl LeaseRow {
    pub(crate) const COLUMNS: &'static str = "l.id, l.state, l.fence, l.bucket_id, l.credential_id";

    pub(crate) fn from_row(r: &sqlx::postgres::PgRow) -> Result<Self, ThreadsError> {
        let state: String = r.try_get("state").map_err(unavailable)?;
        Ok(Self {
            id: r.try_get("id").map_err(unavailable)?,
            state: state.parse().map_err(|_| unavailable("state"))?,
            fence: r.try_get("fence").map_err(unavailable)?,
            bucket_id: r.try_get("bucket_id").map_err(unavailable)?,
            credential_id: r.try_get("credential_id").map_err(unavailable)?,
        })
    }
}

/// The production seat provider.
pub struct Pool {
    events: Events,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for Pool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pool").finish_non_exhaustive()
    }
}

/// Which lease event `acquire` emits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Announce {
    Acquired,
    /// The caller emits its own (`threads.lease.rotated`).
    Nothing,
}

/// The chosen bucket of an eligibility query.
#[derive(Debug, Clone)]
pub(crate) struct Choice {
    pub(crate) bucket_id: Uuid,
    pub(crate) label: String,
    pub(crate) credential_id: Uuid,
}

/// The eligibility conditions shared by acquire, eligible and the preview: provider matches, the
/// bucket is healthy (or finished cooling), the person may use it and a credential exists.
/// `$1` provider, `$2` person, `$3` now. Slots are checked separately.
const ELIGIBLE: &str = "b.provider = $1 AND b.removed_at IS NULL
    AND (b.status = 'ok' OR (b.status = 'cooling' AND b.cooling_until <= $3))
    AND ((b.sharing IN ('personal', 'org_seat') AND b.holder_id = $2)
         OR (b.sharing = 'pooled' AND EXISTS (SELECT 1 FROM threads.pooled_acceptance)))";

/// The connection state of `$2` on provider `$1` (OS5b-1 D3): over the buckets the person may use
/// (their own personal or `org_seat` bucket, or a pooled one whether or not an acceptance is
/// recorded) that have a live credential and are not removed, whether any is `ok` or `cooling`,
/// and whether any is `unhealthy`. `disabled` and `draining` buckets count as neither.
const CONNECTION_SQL: &str = "SELECT
        COALESCE(bool_or(b.status IN ('ok', 'cooling')), false),
        COALESCE(bool_or(b.status = 'unhealthy'), false)
     FROM threads.capacity_bucket b
     WHERE b.provider = $1 AND b.removed_at IS NULL
       AND ((b.sharing IN ('personal', 'org_seat') AND b.holder_id = $2) OR b.sharing = 'pooled')
       AND EXISTS (SELECT 1 FROM threads.pool_credential c
                   WHERE c.bucket_id = b.id AND c.revoked_at IS NULL)";

/// The slots a bucket may use at once for a thread on the runner `$4` (`NULL` when unknown).
///
/// A Codex (`openai`) bucket's login is one `auth.json`. Threads on a host runner share one file
/// per login (threadd's shared mode, ADR-0054 "Amendment (2026-12-09)"), so there the bucket
/// offers its stored slots, but only while every lease it has belongs to a thread pinned to that
/// same runner (a lease whose thread has no sandbox row counts as another runner). Anywhere else
/// one `auth.json` is one machine at a time: one slot, whatever the row stores.
const SLOTS: &str = "(CASE WHEN b.provider <> 'openai' THEN b.slots
     WHEN EXISTS (SELECT 1 FROM threads.runner_profile p WHERE p.name = $4 AND p.kind = 'host')
      AND NOT EXISTS (SELECT 1 FROM threads.pool_lease l
            LEFT JOIN threads.sandbox s ON s.thread_id = l.thread_id
            WHERE l.bucket_id = b.id AND l.state <> 'released' AND s.runner IS DISTINCT FROM $4)
     THEN b.slots ELSE 1 END)";

/// The bucket has a free slot for a thread on the runner `$4` (see [`SLOTS`]).
fn has_slot() -> String {
    format!(
        "((SELECT count(*) FROM threads.pool_lease l
         WHERE l.bucket_id = b.id AND l.state <> 'released') < {SLOTS})"
    )
}

const ORDER: &str = "(b.sharing = 'pooled'),
    CASE WHEN u.resets_at IS NOT NULL AND u.resets_at <= $3 THEN 0 ELSE COALESCE(u.used_pct, 0) END,
    b.label";

impl Pool {
    /// A pool over the platform's events and clock.
    #[must_use]
    pub fn new(events: Events, clock: Arc<dyn Clock>) -> Self {
        Self { events, clock }
    }

    pub(crate) async fn choose(
        tx: &mut Tx,
        provider: BucketProvider,
        owner: UserId,
        now: Timestamp,
        runner: Option<&str>,
        lock: bool,
    ) -> Result<Option<Choice>, ThreadsError> {
        let sql = format!(
            "SELECT b.id, b.label, c.id AS credential_id
             FROM threads.capacity_bucket b
             JOIN threads.pool_credential c ON c.bucket_id = b.id AND c.revoked_at IS NULL
             LEFT JOIN threads.pool_usage u ON u.bucket_id = b.id AND u.window_kind = 'weekly'
             WHERE {ELIGIBLE} AND {}
             ORDER BY {ORDER}
             LIMIT 1 {}",
            has_slot(),
            if lock {
                "FOR UPDATE OF b SKIP LOCKED"
            } else {
                ""
            }
        );
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(provider.as_str())
            .bind(owner.as_uuid())
            .bind(now)
            .bind(runner)
            .fetch_optional(&mut **tx)
            .await
            .map_err(unavailable)?;
        row.map(|r| {
            Ok(Choice {
                bucket_id: r.try_get("id").map_err(unavailable)?,
                label: account::public_label(
                    &r.try_get::<String, _>("label").map_err(unavailable)?,
                ),
                credential_id: r.try_get("credential_id").map_err(unavailable)?,
            })
        })
        .transpose()
    }

    /// Leases a seat: takes the quota row lock, chooses a bucket, writes the lease with the next
    /// fence. The caller emits the lease event (see [`Announce`]).
    pub(crate) async fn lease(
        &self,
        tx: &mut Tx,
        request: &LeaseRequest,
        announce: Announce,
    ) -> Result<LeaseOutcome, ThreadsError> {
        // A local model: no account, no row (OS5d-1 D3).
        let Some(provider) = request.provider else {
            return Ok(LeaseOutcome::Leased(LeaseGrant::default()));
        };
        sqlx::query("SELECT id FROM threads.capacity_quota WHERE id = 1 FOR UPDATE")
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
        // Admission names the runner it resolved; a running thread (rotation, handover) is pinned.
        let runner = match &request.runner {
            Some(runner) => Some(runner.clone()),
            None => sqlx::query_scalar("SELECT runner FROM threads.sandbox WHERE thread_id = $1")
                .bind(request.thread_id.as_uuid())
                .fetch_optional(&mut **tx)
                .await
                .map_err(unavailable)?,
        };
        let Some(choice) = Self::choose(
            tx,
            provider,
            request.owner,
            request.now,
            runner.as_deref(),
            true,
        )
        .await?
        else {
            return Ok(LeaseOutcome::NoEligibleSeat);
        };
        let fence: i64 = sqlx::query_scalar(
            "UPDATE threads.capacity_quota SET next_fence = next_fence + 1, updated_at = $1
             WHERE id = 1 RETURNING next_fence - 1",
        )
        .bind(request.now)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        let lease_id = Uuid::now_v7();
        let (holder_kind, holder_ref) = match request.kind {
            ThreadKind::Interactive => ("thread", format!("TH-{}", request.thread_number)),
            ThreadKind::LoopRun => ("loop_run", format!("TH-{}", request.thread_number)),
        };
        sqlx::query(
            "INSERT INTO threads.pool_lease
                (id, state, fence, holder_kind, holder_ref, thread_id, bucket_id, credential_id, acquired_at)
             VALUES ($1, 'active', $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(lease_id)
        .bind(fence)
        .bind(holder_kind)
        .bind(&holder_ref)
        .bind(request.thread_id.as_uuid())
        .bind(choice.bucket_id)
        .bind(choice.credential_id)
        .bind(request.now)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        if announce == Announce::Acquired {
            let row = repo::read_system(tx, Which::Id(request.thread_id.as_uuid()), false).await?;
            emit_thread_event(
                &self.events,
                tx,
                &row,
                "threads.lease.acquired",
                &LeaseAcquiredV1 {
                    lease_id,
                    bucket_id: choice.bucket_id,
                    bucket: choice.label,
                    fence,
                },
            )
            .await?;
        }
        Ok(LeaseOutcome::Leased(LeaseGrant {
            lease_id: Some(lease_id),
            fence: Some(fence),
        }))
    }

    /// Completes every `releasing` lease of the thread (the credential is confirmed gone) and
    /// emits `threads.lease.released` for each. Returns how many it completed.
    pub(crate) async fn complete(
        &self,
        tx: &mut Tx,
        thread: Uuid,
        now: Timestamp,
        only: Option<&[Uuid]>,
    ) -> Result<usize, ThreadsError> {
        let rows = sqlx::query(
            "UPDATE threads.pool_lease l SET state = 'released', released_at = $2
             FROM threads.capacity_bucket b
             WHERE l.thread_id = $1 AND l.state = 'releasing' AND b.id = l.bucket_id
               AND ($3::uuid[] IS NULL OR l.id = ANY($3))
             RETURNING l.id, b.label, l.release_reason",
        )
        .bind(thread)
        .bind(now)
        .bind(only)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        if rows.is_empty() {
            return Ok(0);
        }
        let row = repo::read_system(tx, Which::Id(thread), false).await?;
        for r in &rows {
            let reason: Option<String> = r.try_get("release_reason").map_err(unavailable)?;
            emit_thread_event(
                &self.events,
                tx,
                &row,
                "threads.lease.released",
                &LeaseReleasedV1 {
                    lease_id: r.try_get("id").map_err(unavailable)?,
                    bucket: account::public_label(
                        &r.try_get::<String, _>("label").map_err(unavailable)?,
                    ),
                    reason: reason.unwrap_or_default(),
                },
            )
            .await?;
        }
        Ok(rows.len())
    }
}

/// Emits a thread-scoped event with the thread's ACL snapshot (leases are the thread's).
pub(crate) async fn emit_thread_event(
    events: &Events,
    tx: &mut Tx,
    row: &ThreadRow,
    kind: &str,
    payload: &impl Serialize,
) -> Result<(), ThreadsError> {
    crate::service::emit_for(events, tx, row, kind, payload)
        .await
        .map_err(ThreadsError::from)
}

#[async_trait]
impl LeaseProvider for Pool {
    async fn acquire(
        &self,
        tx: &mut Tx,
        request: &LeaseRequest,
    ) -> Result<LeaseOutcome, ThreadsError> {
        self.lease(tx, request, Announce::Acquired).await
    }

    async fn release(
        &self,
        tx: &mut Tx,
        thread: ThreadId,
        reason: &str,
    ) -> Result<(), ThreadsError> {
        let now = self.clock.now();
        let released = sqlx::query(
            "UPDATE threads.pool_lease SET state = 'releasing', release_requested_at = $2,
                    release_reason = left($3, 200)
             WHERE thread_id = $1 AND state = 'active'",
        )
        .bind(thread.as_uuid())
        .bind(now)
        .bind(reason)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
        if released == 0 {
            return Ok(());
        }
        // A thread whose sandbox never existed has no credential to scrub: free the slot now.
        let has_sandbox: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM threads.sandbox WHERE thread_id = $1)",
        )
        .bind(thread.as_uuid())
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        if !has_sandbox {
            self.complete(tx, thread.as_uuid(), now, None).await?;
        }
        Ok(())
    }

    async fn confirm_released(&self, tx: &mut Tx, thread: ThreadId) -> Result<usize, ThreadsError> {
        self.complete(tx, thread.as_uuid(), self.clock.now(), None)
            .await
    }

    async fn confirm_leases_released(
        &self,
        tx: &mut Tx,
        thread: ThreadId,
        leases: &[Uuid],
    ) -> Result<usize, ThreadsError> {
        self.complete(tx, thread.as_uuid(), self.clock.now(), Some(leases))
            .await
    }

    async fn eligible(
        &self,
        tx: &mut Tx,
        user: UserId,
        provider: BucketProvider,
    ) -> Result<bool, ThreadsError> {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT EXISTS (
                SELECT 1 FROM threads.capacity_bucket b
                JOIN threads.pool_credential c ON c.bucket_id = b.id AND c.revoked_at IS NULL
                WHERE {ELIGIBLE})"
        )))
        .bind(provider.as_str())
        .bind(user.as_uuid())
        .bind(self.clock.now())
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)
    }

    async fn seat_exists(
        &self,
        tx: &mut Tx,
        user: UserId,
        provider: BucketProvider,
    ) -> Result<bool, ThreadsError> {
        sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM threads.capacity_bucket b
                JOIN threads.pool_credential c ON c.bucket_id = b.id AND c.revoked_at IS NULL
                WHERE b.provider = $1 AND b.status <> 'disabled' AND b.removed_at IS NULL
                  AND ((b.sharing IN ('personal', 'org_seat') AND b.holder_id = $2)
                       OR (b.sharing = 'pooled'
                           AND EXISTS (SELECT 1 FROM threads.pooled_acceptance))))",
        )
        .bind(provider.as_str())
        .bind(user.as_uuid())
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)
    }

    async fn connection(
        &self,
        tx: &mut Tx,
        user: UserId,
        provider: BucketProvider,
    ) -> Result<SeatConnection, ThreadsError> {
        let (live, refused): (bool, bool) = sqlx::query_as(CONNECTION_SQL)
            .bind(provider.as_str())
            .bind(user.as_uuid())
            .fetch_one(&mut **tx)
            .await
            .map_err(unavailable)?;
        Ok(if live {
            SeatConnection::Connected
        } else if refused {
            SeatConnection::SignInExpired
        } else {
            SeatConnection::NotConnected
        })
    }

    async fn queue_estimate(
        &self,
        tx: &mut Tx,
        provider: BucketProvider,
    ) -> Result<Option<Timestamp>, ThreadsError> {
        let row = sqlx::query(
            "SELECT count(*) FILTER (WHERE b.status = 'ok') AS ok_count,
                    min(b.cooling_until) FILTER (WHERE b.status = 'cooling') AS soonest
             FROM threads.capacity_bucket b
             JOIN threads.pool_credential c ON c.bucket_id = b.id AND c.revoked_at IS NULL
             WHERE b.provider = $1 AND b.removed_at IS NULL",
        )
        .bind(provider.as_str())
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        let ok: i64 = row.try_get("ok_count").map_err(unavailable)?;
        if ok > 0 {
            return Ok(None);
        }
        row.try_get("soonest").map_err(unavailable)
    }

    async fn queue_reason(
        &self,
        tx: &mut Tx,
        user: UserId,
        provider: BucketProvider,
    ) -> Result<wrapt_threads_api::QueueReason, ThreadsError> {
        use wrapt_threads_api::QueueReason;
        // Buckets with a credential that are healthy (or done cooling), per provider; the person
        // may use them when they hold the seat, or when it is pooled and accepted.
        let (usable, pooled_unaccepted): (i64, i64) = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE (b.sharing IN ('personal', 'org_seat') AND b.holder_id = $2)
                                        OR (b.sharing = 'pooled' AND a.accepted)),
                    count(*) FILTER (WHERE b.sharing = 'pooled' AND NOT a.accepted)
             FROM threads.capacity_bucket b
             JOIN threads.pool_credential c ON c.bucket_id = b.id AND c.revoked_at IS NULL
             CROSS JOIN (SELECT EXISTS (SELECT 1 FROM threads.pooled_acceptance) AS accepted) a
             WHERE b.provider = $1 AND b.removed_at IS NULL
               AND (b.status = 'ok' OR b.status = 'cooling')",
        )
        .bind(provider.as_str())
        .bind(user.as_uuid())
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        Ok(if usable == 0 && pooled_unaccepted > 0 {
            QueueReason::PooledAcceptanceRequired
        } else {
            QueueReason::NoFreeSeat
        })
    }

    async fn preview(
        &self,
        tx: &mut Tx,
        user: UserId,
        provider: BucketProvider,
        runner: Option<&str>,
    ) -> Result<SeatPreview, ThreadsError> {
        let now = self.clock.now();
        let Some(choice) = Self::choose(tx, provider, user, now, runner, false).await? else {
            return Ok(SeatPreview::None);
        };
        let free: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT COALESCE(sum({SLOTS} - (SELECT count(*) FROM threads.pool_lease l
                        WHERE l.bucket_id = b.id AND l.state <> 'released')), 0)::bigint
             FROM threads.capacity_bucket b
             JOIN threads.pool_credential c ON c.bucket_id = b.id AND c.revoked_at IS NULL
             WHERE {ELIGIBLE} AND {}",
            has_slot()
        )))
        .bind(provider.as_str())
        .bind(user.as_uuid())
        .bind(now)
        .bind(runner)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        let usage = |kind: &'static str| {
            sqlx::query_scalar::<_, f64>(
                "SELECT used_pct FROM threads.pool_usage
                 WHERE bucket_id = $1 AND window_kind = $2
                   AND (resets_at IS NULL OR resets_at > $3)",
            )
            .bind(choice.bucket_id)
            .bind(kind)
            .bind(now)
        };
        let five_hour_pct = usage("five_hour")
            .fetch_optional(&mut **tx)
            .await
            .map_err(unavailable)?;
        let weekly_pct = usage("weekly")
            .fetch_optional(&mut **tx)
            .await
            .map_err(unavailable)?;
        Ok(SeatPreview::Free {
            bucket: choice.label,
            free_slots: free,
            five_hour_pct,
            weekly_pct,
        })
    }
}

/// The seat pool REST service over the Threads dependencies (administrators and members).
#[must_use]
pub fn service(deps: crate::ThreadsDeps) -> Arc<dyn wrapt_threads_api::SeatPoolService> {
    Arc::new(crate::service::Service::new(deps))
}

/// The production seat pool as a trait object.
#[must_use]
pub fn pool(events: Events, clock: Arc<dyn Clock>) -> Arc<dyn LeaseProvider> {
    Arc::new(Pool::new(events, clock))
}
