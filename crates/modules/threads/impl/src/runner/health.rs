//! Runner health and per-runner capacity (OV4a, ADR-0117 section 5).
//!
//! Health is read from the profile's lease, never stored. The admission gate reads **lease
//! liveness** on its own, regardless of `enabled`: a pinned thread on a disabled profile whose
//! lease ran out is still offline (it must not look "disabled and therefore fine").
//!
//! | State | When |
//! |---|---|
//! | `disabled` | the profile is not enabled (display only) |
//! | `online` | a lease row exists and `expires_at > now` |
//! | `offline` | a lease row exists and has expired; `last_seen` is `renewed_at` |
//! | `never_seen` | no lease row: no control plane polled the profile yet (offline for admission) |
//!
//! A runner that **starts** is offline too, and [`LeaseTimes::starting_until`] says until about
//! when: its new process polls, but the lease still protects the former one, so nothing is served
//! (ADR-0117 section 5). It is never `online` then, although the lease can still be live.

use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_db::Tx;
use wrapt_threads_api::{RunnerHealth, RunnerState};

use super::lease::MAX_OPERATION;
use super::repo::ProfileRow;

use crate::service::Failure;

/// A process that waits for the lease keeps asking, at least once a minute. One that has not asked
/// for this long is gone.
const WAITING_GONE: jiff::SignedDuration = jiff::SignedDuration::from_secs(150);

/// What health reads of a lease row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LeaseTimes {
    pub(crate) expires_at: Timestamp,
    pub(crate) renewed_at: Timestamp,
    /// Another process that wants the lease.
    pub(crate) waiting: Option<Waiting>,
}

/// A process that polls for a profile while another owner's lease protects it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Waiting {
    pub(crate) since: Timestamp,
    pub(crate) seen: Timestamp,
    /// Its machine showed that the former owner has ended: only the lease itself is waited out.
    pub(crate) ended: bool,
}

impl LeaseTimes {
    fn from_row(r: &sqlx::postgres::PgRow) -> Result<Self, Failure> {
        let since: Option<Timestamp> = r.try_get("waiting_since")?;
        let seen: Option<Timestamp> = r.try_get("waiting_seen")?;
        let ended: Option<bool> = r.try_get("waiting_ended")?;
        // Once it has the lease, the process that waited is the owner.
        let other: bool = r.try_get("other")?;
        Ok(Self {
            expires_at: r.try_get("expires_at")?,
            renewed_at: r.try_get("renewed_at")?,
            waiting: since
                .zip(seen)
                .filter(|_| other)
                .map(|(since, seen)| Waiting {
                    since,
                    seen,
                    ended: ended.unwrap_or(false),
                }),
        })
    }

    /// Whether the owner of the lease serves the profile at `now`: the lease is alive
    /// (`expires_at > now`), and no new process waits for it while the owner is silent.
    pub(crate) fn live(&self, now: Timestamp) -> bool {
        self.unexpired(now) && self.starting_until(now).is_none()
    }

    fn unexpired(&self, now: Timestamp) -> bool {
        self.expires_at.as_microsecond() > now.as_microsecond()
    }

    /// Until about when a new process waits for the lease, when one does: it polled lately, and the
    /// owner has not renewed the lease since it first came. While the owner goes on renewing (a
    /// rolling update, a second copy of a machine) the profile is served and nothing starts.
    pub(crate) fn starting_until(&self, now: Timestamp) -> Option<Timestamp> {
        let waiting = self.waiting?;
        let age = now.as_jiff().duration_since(waiting.seen.as_jiff());
        if age > WAITING_GONE || (self.unexpired(now) && self.renewed_at > waiting.since) {
            return None;
        }
        if waiting.ended {
            return Some(self.expires_at);
        }
        let grace = jiff::SignedDuration::try_from(MAX_OPERATION).ok()?;
        Some(Timestamp::from_jiff(self.expires_at.as_jiff() + grace))
    }
}

/// The lease row of a profile, when one exists.
pub(crate) async fn lease_times(tx: &mut Tx, profile: &str) -> Result<Option<LeaseTimes>, Failure> {
    let row = sqlx::query(
        "SELECT expires_at, renewed_at, waiting_since, waiting_seen, waiting_ended,
                waiting_owner IS DISTINCT FROM owner_id AS other
         FROM threads.runner_lease WHERE profile = $1",
    )
    .bind(profile)
    .fetch_optional(&mut **tx)
    .await?;
    row.as_ref().map(LeaseTimes::from_row).transpose()
}

/// The lease liveness of a profile at `now`: whether it is live, and when it was last seen.
pub(crate) fn liveness(lease: Option<LeaseTimes>, now: Timestamp) -> (bool, Option<Timestamp>) {
    (
        lease.is_some_and(|l| l.live(now)),
        lease.map(|l| l.renewed_at),
    )
}

/// The health shown for a profile and its last-seen time.
#[must_use]
pub(crate) fn health(
    enabled: bool,
    lease: Option<LeaseTimes>,
    now: Timestamp,
) -> (RunnerHealth, Option<Timestamp>) {
    let last_seen = lease.map(|l| l.renewed_at);
    let state = if !enabled {
        RunnerHealth::Disabled
    } else {
        match lease {
            None => RunnerHealth::NeverSeen,
            Some(l) if l.live(now) => RunnerHealth::Online,
            Some(_) => RunnerHealth::Offline,
        }
    };
    (state, last_seen)
}

/// The one state vocabulary of a runner (OV4e, plan D1), by precedence: `retired`, `disabled`,
/// `draining`, `never_seen`, `offline`, `full` (online with the announced `max_running` reached),
/// `online`. `running` is the count admission uses.
#[must_use]
pub(crate) fn state(
    row: &ProfileRow,
    lease: Option<LeaseTimes>,
    running: i64,
    now: Timestamp,
) -> RunnerState {
    if row.retired_at.is_some() {
        return RunnerState::Retired;
    }
    if !row.enabled {
        return RunnerState::Disabled;
    }
    if row.draining_since.is_some() {
        return RunnerState::Draining;
    }
    match lease {
        None => RunnerState::NeverSeen,
        Some(l) if !l.live(now) => RunnerState::Offline,
        Some(_) => match announced_max(&row.capabilities) {
            Some(max) if running >= i64::from(max) => RunnerState::Full,
            _ => RunnerState::Online,
        },
    }
}

/// The `max_running` a runner announced: a positive integer; absent or anything else means no
/// cap.
#[must_use]
pub(crate) fn announced_max(capabilities: &Value) -> Option<u32> {
    capabilities
        .get("max_running")
        .and_then(Value::as_u64)
        .filter(|n| *n > 0)
        .and_then(|n| u32::try_from(n).ok())
}

/// How many threads run on `profile`: the predicate of [`crate::admission::occupancy`] filtered by
/// the sandbox's pinned runner. `except` leaves one thread out (the one being admitted).
pub(crate) async fn running_on(
    tx: &mut Tx,
    profile: &str,
    except: Option<Uuid>,
) -> Result<i64, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT count(*)
         FROM threads.sandbox s JOIN threads.thread t ON t.id = s.thread_id
         WHERE t.status <> 'queued'
           AND (s.state NOT IN ('suspended_hot', 'suspended_cold', 'terminated', 'failed')
                OR (s.desired_state = 'running' AND t.status IN ('provisioning', 'resuming')))
           AND ($2::uuid IS NULL OR t.id <> $2)
           AND s.runner = $1",
    )
    .bind(profile)
    .bind(except)
    .fetch_one(&mut **tx)
    .await?)
}

/// Running counts of every profile at once (the admin list), by profile name.
pub(crate) async fn running_by_profile(
    tx: &mut Tx,
) -> Result<std::collections::BTreeMap<String, i64>, Failure> {
    let rows = sqlx::query(
        "SELECT s.runner, count(*) AS n
         FROM threads.sandbox s JOIN threads.thread t ON t.id = s.thread_id
         WHERE t.status <> 'queued'
           AND (s.state NOT IN ('suspended_hot', 'suspended_cold', 'terminated', 'failed')
                OR (s.desired_state = 'running' AND t.status IN ('provisioning', 'resuming')))
         GROUP BY s.runner",
    )
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|r| Ok((r.try_get("runner")?, r.try_get("n")?)))
        .collect()
}

/// Every lease row, by profile (the admin list).
pub(crate) async fn all_leases(
    tx: &mut Tx,
) -> Result<std::collections::BTreeMap<String, LeaseTimes>, Failure> {
    let rows = sqlx::query(
        "SELECT profile, expires_at, renewed_at, waiting_since, waiting_seen, waiting_ended,
                waiting_owner IS DISTINCT FROM owner_id AS other
         FROM threads.runner_lease",
    )
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|r| Ok((r.try_get("profile")?, LeaseTimes::from_row(r)?)))
        .collect()
}
