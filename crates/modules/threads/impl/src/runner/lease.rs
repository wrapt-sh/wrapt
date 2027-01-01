//! The fenced lease of a runner profile (ADR-0117 section 5).
//!
//! One control-plane process owns a profile at a time. It renews the lease with each poll. A
//! lease lasts [`TTL`]; another owner may take it over only after `expires_at +
//! `[`MAX_OPERATION`] (the longest provider call, so no call of the former owner is still in
//! flight), and the takeover bumps the epoch. Reports carry the epoch; a lower one is stale.
//!
//! * A poll that names an `owner` is **fenced**: a unique process incarnation id.
//! * A poll without one is the **legacy mode**: the owner is `legacy:<account>` and the lease is
//!   not fenced, so epoch-less reports are accepted until a fenced owner has held the profile
//!   (`fenced` is then set for good).

use std::collections::BTreeMap;
use std::time::Duration;

use sqlx::Row;
use wrapt_core::Timestamp;
use wrapt_db::Tx;
use wrapt_threads_api::ThreadsError;

use crate::service::{Failure, unavailable};

/// How long a lease lasts without a renewal.
pub const TTL: Duration = Duration::from_secs(90);
/// The longest provider call: a snapshot is 900 s plus a margin. Takeover waits this long after
/// the lease expired.
pub const MAX_OPERATION: Duration = Duration::from_secs(960);

/// Who is polling: a fenced incarnation, or the legacy account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Owner {
    pub(crate) id: String,
    pub(crate) fenced: bool,
}

impl Owner {
    /// The owner of a poll: the named incarnation, or `legacy:<account>`.
    pub(crate) fn of(owner: Option<&str>, account: &str) -> Self {
        match owner.map(str::trim).filter(|o| !o.is_empty()) {
            Some(id) => Self {
                id: id.to_owned(),
                fenced: true,
            },
            None => Self {
                id: format!("legacy:{account}"),
                fenced: false,
            },
        }
    }
}

/// The epochs of the profiles a poll named, and whether any lease was acquired or taken over.
#[derive(Debug, Clone, Default)]
pub(crate) struct Acquired {
    pub(crate) epochs: BTreeMap<String, u64>,
    pub(crate) changed: bool,
    /// The profiles of the poll that were unpaired (OV4e): not renewed, not fed, only listed.
    pub(crate) retired: Vec<String>,
}

fn plus(now: Timestamp, d: Duration) -> Timestamp {
    Timestamp::from_jiff(now.as_jiff() + jiff::SignedDuration::from_secs(d.as_secs() as i64))
}

/// Acquires or renews the lease of each profile for `owner` (polled by the service account
/// `account`), in the caller's transaction. A **retired** (unpaired) profile is left out: it is
/// neither renewed nor claimed and the poll does not fail for it; it is listed in
/// [`Acquired::retired`] so the control plane stops serving it (OV4e, plan D8). Only
/// `RunnerRetired` lists a profile: a paired account with a confirmed pairing gets
/// `RunnerNotBound` for a retired profile, as for an unknown one (RS3 D2).
///
/// # Errors
/// `RunnerNotBound` when `account` may not act for a profile (see [`super::binding`]);
/// `RunnerOwned` when a profile is held by another owner whose lease (plus [`MAX_OPERATION`])
/// has not run out; nothing is written then.
pub(crate) async fn renew(
    tx: &mut Tx,
    profiles: &[String],
    owner: &Owner,
    account: &str,
    may_claim: bool,
    now: Timestamp,
) -> Result<Acquired, Failure> {
    let mut out = Acquired::default();
    let expires = plus(now, TTL);
    for profile in profiles {
        // Before the lease row is touched: only the bound account (or the first claimant of a
        // claimable profile, or the controller that already holds the lease) may poll. An
        // unpair that commits between the first look and the claim is the same answer.
        match super::binding::authorize_claiming(tx, account, profile, Some(owner), may_claim, now)
            .await
        {
            Err(Failure::Error(ThreadsError::RunnerRetired)) => {
                out.retired.push(profile.clone());
                continue;
            }
            other => other?,
        }
        let row = sqlx::query(
            "SELECT owner_id, epoch, expires_at FROM threads.runner_lease
             WHERE profile = $1 FOR UPDATE",
        )
        .bind(profile)
        .fetch_optional(&mut **tx)
        .await?;
        let epoch = match row {
            None => {
                sqlx::query(
                    "INSERT INTO threads.runner_lease
                        (profile, owner_id, epoch, fenced, expires_at, renewed_at)
                     VALUES ($1, $2, 1, $3, $4, $5)",
                )
                .bind(profile)
                .bind(&owner.id)
                .bind(owner.fenced)
                .bind(expires)
                .bind(now)
                .execute(&mut **tx)
                .await?;
                out.changed = true;
                1
            }
            Some(r) => {
                let held: String = r.try_get("owner_id")?;
                let epoch: i64 = r.try_get("epoch")?;
                let until: Timestamp = r.try_get("expires_at")?;
                if held == owner.id {
                    sqlx::query(
                        "UPDATE threads.runner_lease SET expires_at = $2, renewed_at = $3
                         WHERE profile = $1",
                    )
                    .bind(profile)
                    .bind(expires)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;
                    epoch
                } else if now.as_jiff() < plus(until, MAX_OPERATION).as_jiff() {
                    return Err(ThreadsError::RunnerOwned.into());
                } else {
                    // Takeover: a new owner, a new epoch. `fenced` is never reset.
                    sqlx::query(
                        "UPDATE threads.runner_lease SET owner_id = $2, epoch = epoch + 1,
                            fenced = fenced OR $3, expires_at = $4, renewed_at = $5
                         WHERE profile = $1",
                    )
                    .bind(profile)
                    .bind(&owner.id)
                    .bind(owner.fenced)
                    .bind(expires)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;
                    out.changed = true;
                    epoch + 1
                }
            }
        };
        out.epochs
            .insert(profile.clone(), u64::try_from(epoch).map_err(unavailable)?);
    }
    Ok(out)
}

/// `RunnerOwned` when another owner holds the profile's lease (the same rule as [`renew`]: until
/// `expires_at +` [`MAX_OPERATION`]); otherwise `Ok`. It never writes and takes no lock, so a
/// read-only caller (the secret delivery) neither acquires nor renews a lease.
///
/// # Errors
/// `RunnerOwned`.
pub(crate) async fn ensure_not_held_by_other(
    tx: &mut Tx,
    profile: &str,
    owner: &Owner,
    now: Timestamp,
) -> Result<(), Failure> {
    let row =
        sqlx::query("SELECT owner_id, expires_at FROM threads.runner_lease WHERE profile = $1")
            .bind(profile)
            .fetch_optional(&mut **tx)
            .await?;
    let Some(row) = row else { return Ok(()) };
    let held: String = row.try_get("owner_id")?;
    let until: Timestamp = row.try_get("expires_at")?;
    if held != owner.id && now.as_jiff() < plus(until, MAX_OPERATION).as_jiff() {
        return Err(ThreadsError::RunnerOwned.into());
    }
    Ok(())
}

/// Releases the lease of `profile` while `owner` holds it: the lease lapses for the whole grace
/// (`expires_at` becomes at most `now - MAX_OPERATION`), so the next owner takes it over at once
/// through [`renew`], which bumps the epoch. Nothing else changes: owner, epoch, `fenced` and
/// `renewed_at` (the last seen of health) stay, which is what the passage of the grace would have
/// done to the row. The caller must have proved that no call of `owner` is in flight (ADR-0117
/// §5: the managed runner's supervisor does, through [`super::local::release_lease`], and the
/// machine of a paired runner, through [`super::ended`]). Whether the lease was shortened: false
/// when another owner, or nobody, holds it, or when it has already lapsed for the whole grace (a
/// repeated release).
///
/// # Errors
/// `Unavailable` when the row cannot be written.
pub(crate) async fn release(
    tx: &mut Tx,
    profile: &str,
    owner: &str,
    now: Timestamp,
) -> Result<bool, Failure> {
    let grace = jiff::SignedDuration::try_from(MAX_OPERATION).map_err(unavailable)?;
    let lapsed = Timestamp::from_jiff(now.as_jiff() - grace);
    let changed = sqlx::query(
        "UPDATE threads.runner_lease SET expires_at = $3
         WHERE profile = $1 AND owner_id = $2 AND expires_at > $3",
    )
    .bind(profile)
    .bind(owner)
    .bind(lapsed)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(changed > 0)
}

/// Notes that `owner` waits for the leases of `profiles` that others still hold, so the screens say
/// "starting" and not "online" ([`super::health`]). A poll that was refused wrote nothing, so this
/// is a transaction of its own. Only for an owner whose account is bound to the profile.
///
/// # Errors
/// `Unavailable` when the rows cannot be written.
pub(crate) async fn note_waiting(
    tx: &mut Tx,
    profiles: &[String],
    owner: &Owner,
    account: &str,
    now: Timestamp,
) -> Result<(), Failure> {
    let grace = jiff::SignedDuration::try_from(MAX_OPERATION).map_err(unavailable)?;
    sqlx::query(
        "UPDATE threads.runner_lease l
         SET waiting_since = CASE WHEN waiting_owner = $2 THEN waiting_since ELSE $4 END,
             waiting_ended = waiting_owner = $2 AND waiting_ended IS TRUE,
             waiting_owner = $2, waiting_seen = $4
         WHERE profile = ANY($1) AND owner_id <> $2 AND expires_at > $5
           AND EXISTS (SELECT 1 FROM threads.runner_binding b
                       WHERE b.profile = l.profile AND b.account = $3)",
    )
    .bind(profiles)
    .bind(&owner.id)
    .bind(account)
    .bind(now)
    .bind(Timestamp::from_jiff(now.as_jiff() - grace))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The owner that holds the lease of `profile`, live or lapsed, when a lease exists.
pub(crate) async fn holder(tx: &mut Tx, profile: &str) -> Result<Option<String>, Failure> {
    Ok(
        sqlx::query_scalar("SELECT owner_id FROM threads.runner_lease WHERE profile = $1")
            .bind(profile)
            .fetch_optional(&mut **tx)
            .await?,
    )
}

/// The lease epoch of a profile, when a lease exists.
pub(crate) async fn epoch_of(tx: &mut Tx, profile: &str) -> Result<Option<u64>, Failure> {
    let epoch: Option<i64> =
        sqlx::query_scalar("SELECT epoch FROM threads.runner_lease WHERE profile = $1")
            .bind(profile)
            .fetch_optional(&mut **tx)
            .await?;
    epoch
        .map(|e| u64::try_from(e).map_err(unavailable).map_err(Failure::from))
        .transpose()
}

/// `409 stale_epoch` unless the report's epoch is acceptable for the sandbox's profile: no lease
/// yet, or an epoch not lower than the lease's, or no epoch while no fenced owner has held the
/// profile (an older control plane).
///
/// # Errors
/// `StaleEpoch`.
pub(crate) async fn check_epoch(
    tx: &mut Tx,
    sandbox: &str,
    epoch: Option<u64>,
) -> Result<(), Failure> {
    let row = sqlx::query(
        "SELECT l.epoch, l.fenced FROM threads.sandbox s
         JOIN threads.runner_lease l ON l.profile = s.runner WHERE s.id = $1",
    )
    .bind(sandbox)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else { return Ok(()) };
    let current: i64 = row.try_get("epoch")?;
    let fenced: bool = row.try_get("fenced")?;
    match epoch {
        Some(e) if i64::try_from(e).unwrap_or(i64::MAX) < current => {
            Err(ThreadsError::StaleEpoch.into())
        }
        None if fenced => Err(ThreadsError::StaleEpoch.into()),
        _ => Ok(()),
    }
}
