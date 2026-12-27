//! Control-plane accounts bound to their runner profiles (OV4a, ADR-0117 amendment, plan D4).
//!
//! The route guard says an account is *a* control-plane account; this module says which
//! profiles it may act for. `threads.runner_binding (profile, account)` holds the pairs; the
//! account is the service account's **name**.
//!
//! * A profile bound to the caller: allowed.
//! * A profile bound only to other accounts: `403 forbidden`. A sandbox of such a profile is `404`
//!   to a **paired** runner's account, as an unknown sandbox is (plan D1, ADR-0125).
//! * An **unbound** profile may be claimed only by a *claiming* call (poll, announce, secret
//!   delivery) and only when it is claimable: no lease row, or a lease past its takeover window
//!   (`expires_at + MAX_OPERATION`). The claim is serialized by a transaction advisory lock on
//!   the profile name and re-checked under it, so two accounts racing for a fresh profile have
//!   one winner. An unbound profile with a live or still-protected lease is refused to
//!   everything except a poll whose lease owner id equals the current lease owner: that renewal
//!   proves continuity of the controller that already holds the lease, and binds its account.
//! * A **retired** (unpaired) profile is refused first by every path here: `409 runner_retired`
//!   (announce, secret delivery, the profile read), `403` on sandbox routes (`404` for a paired
//!   runner's account, see [`authorize_sandbox`]); a poll leaves it
//!   out and lists it instead (see [`super::lease::renew`]). It is never claimed. A **paired**
//!   runner's account with a confirmed pairing gets `403 runner_not_bound` instead of the `409`
//!   (and the poll fails with it instead of listing the profile), as for an unknown profile
//!   (RS3 D2, [`refuse_retired`]).
//! * The profile read (`GET /sandbox/runners/{name}`, [`authorize_profile`]) claims like announce
//!   and secret delivery. Every sandbox-scoped route needs a **positive** binding
//!   ([`authorize_sandbox`]); it never claims.

use std::time::Duration;

use sqlx::Row;
use wrapt_core::Timestamp;
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_threads_api::ThreadsError;

use super::lease::{MAX_OPERATION, Owner};
use crate::sandbox::{InternalError, system};
use crate::service::Failure;
use crate::{SCHEMA, ThreadsDeps};

fn plus(now: Timestamp, d: Duration) -> Timestamp {
    Timestamp::from_jiff(now.as_jiff() + jiff::SignedDuration::from_secs(d.as_secs() as i64))
}

/// Takes the transaction advisory lock that serializes the claim of `profile` and its unpair.
pub(crate) async fn lock_name(tx: &mut Tx, profile: &str) -> Result<(), Failure> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("threads.runner_binding:{profile}"))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Refuses a **retired** (unpaired) profile, first, whoever asks, so it is never claimed.
///
/// One statement reads whether the profile is retired and whether `account` still has a
/// `confirmed` pairing, so the two come from one snapshot. For a `paired` caller (a paired
/// runner's account) whose pairing is confirmed in that snapshot the answer is
/// `RunnerNotBound(profile)`, exactly what an unknown profile gets on these paths: every retire
/// ends the profile's confirmed pairing and deletes its bindings in one transaction, so such a
/// caller never serves a retired profile and learns nothing about which names were unpaired (RS3
/// D2). Everyone else, a paired caller whose pairing the same unpair just ended included, gets
/// `RunnerRetired`: the listed controller's and the reaper's stop signal.
///
/// # Errors
/// `RunnerRetired`, `RunnerNotBound`.
pub(crate) async fn refuse_retired(
    tx: &mut Tx,
    account: &str,
    profile: &str,
    paired: bool,
) -> Result<(), Failure> {
    let row = sqlx::query(
        "SELECT COALESCE((SELECT p.retired_at IS NOT NULL FROM threads.runner_profile p
                          WHERE p.name = $1), false) AS retired,
                EXISTS (SELECT 1 FROM threads.runner_pairing rp
                        WHERE rp.account_name = $2 AND rp.state = 'confirmed') AS confirmed",
    )
    .bind(profile)
    .bind(account)
    .fetch_one(&mut **tx)
    .await?;
    let (retired, confirmed): (bool, bool) = (row.try_get("retired")?, row.try_get("confirmed")?);
    if !retired {
        return Ok(());
    }
    Err(if paired && confirmed {
        ThreadsError::RunnerNotBound(profile.to_owned()).into()
    } else {
        ThreadsError::RunnerRetired.into()
    })
}

/// Records that `account` may act for `profile` (idempotent).
pub(crate) async fn bind(
    tx: &mut Tx,
    profile: &str,
    account: &str,
    now: Timestamp,
) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO threads.runner_binding (profile, account, bound_at)
         VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
    )
    .bind(profile)
    .bind(account)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The accounts a profile is bound to.
async fn bound_accounts(tx: &mut Tx, profile: &str) -> Result<Vec<String>, Failure> {
    Ok(
        sqlx::query_scalar("SELECT account FROM threads.runner_binding WHERE profile = $1")
            .bind(profile)
            .fetch_all(&mut **tx)
            .await?,
    )
}

/// `Ok` when `account` is bound to `profile`; `Forbidden` otherwise. Never claims.
///
/// # Errors
/// `Forbidden`.
pub(crate) async fn require_bound(
    tx: &mut Tx,
    account: &str,
    profile: &str,
) -> Result<(), Failure> {
    let bound: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM threads.runner_binding WHERE profile = $1 AND account = $2)",
    )
    .bind(profile)
    .bind(account)
    .fetch_one(&mut **tx)
    .await?;
    if bound {
        Ok(())
    } else {
        Err(ThreadsError::Forbidden.into())
    }
}

/// The caller of a claiming operation. `lease_owner` is the owner of a poll (the continuity
/// proof); announce and secret delivery pass `None`, so they never claim a live lease.
///
/// `may_claim` is false for a **paired** runner's account (OV4b, plan D6): it acts only for the
/// profiles it is bound to and never claims an unbound one, whatever its lease says. The same
/// flag says the caller is paired for a retired profile (see [`refuse_retired`]).
///
/// # Errors
/// `RunnerNotBound` (naming the profile).
pub(crate) async fn authorize_claiming(
    tx: &mut Tx,
    account: &str,
    profile: &str,
    lease_owner: Option<&Owner>,
    may_claim: bool,
    now: Timestamp,
) -> Result<(), Failure> {
    // Serialize with the claim of this name (the profile row may not exist yet) and with its
    // unpair, which holds this lock while it retires the profile and expires the lease. Taken
    // before the retired check and for an already bound account too, and kept to the end of the
    // transaction, so the lease renewal that follows cannot run after an unpair committed: a
    // retired profile is never claimed and its lease never renewed.
    lock_name(tx, profile).await?;
    let paired = !may_claim;
    refuse_retired(tx, account, profile, paired).await?;
    let refused = || Failure::from(ThreadsError::RunnerNotBound(profile.to_owned()));
    if require_bound(tx, account, profile).await.is_ok() {
        return Ok(());
    }
    let bound = bound_accounts(tx, profile).await?;
    if bound.iter().any(|a| a == account) {
        return Ok(());
    }
    if !bound.is_empty() || !may_claim {
        return Err(refused());
    }
    // The Lima runner's account acts only for its own profile, bound at setup: it never claims
    // an unbound one (OV4i, ADR-0125 section 3).
    if account == super::lima::ACCOUNT_NAME {
        return Err(ThreadsError::Forbidden.into());
    }
    let lease = sqlx::query(
        "SELECT owner_id, expires_at FROM threads.runner_lease WHERE profile = $1 FOR SHARE",
    )
    .bind(profile)
    .fetch_optional(&mut **tx)
    .await?;
    let claimable = match &lease {
        None => true,
        Some(row) => {
            let held: String = row.try_get("owner_id")?;
            let until: Timestamp = row.try_get("expires_at")?;
            now.as_jiff() >= plus(until, MAX_OPERATION).as_jiff()
                || lease_owner.is_some_and(|o| o.id == held)
        }
    };
    if !claimable {
        return Err(refused());
    }
    bind(tx, profile, account, now).await
}

/// A route that names a profile (`GET /sandbox/runners/{name}`). The controller reads each named
/// profile before its secret fetch, announce and poll, so the read claims under the same rules
/// as announce and secret delivery (no continuity proof, so a live lease is never claimed).
///
/// `may_claim` is false for a paired runner's account (see [`authorize_claiming`]).
///
/// # Errors
/// `RunnerNotBound`, `Unavailable`.
pub async fn authorize_profile(
    deps: &ThreadsDeps,
    account: &str,
    profile: &str,
    may_claim: bool,
) -> Result<(), InternalError> {
    let cx = system(deps);
    let (account, profile) = (account.to_owned(), profile.to_owned());
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (account, profile, now) = (account.clone(), profile.clone(), cx.now());
        Box::pin(
            async move { authorize_claiming(tx, &account, &profile, None, may_claim, now).await },
        )
    })
    .await
    .map_err(ThreadsError::from)?;
    Ok(())
}

/// What one statement says about a sandbox, its runner and the caller, read in a single snapshot.
pub(crate) struct Standing {
    pub(crate) runner: String,
    /// The sandbox's runner was unpaired.
    pub(crate) retired: bool,
    /// The account is bound to the sandbox's runner.
    pub(crate) bound: bool,
    /// The account still has a `confirmed` pairing (an adoption by another pairing marks the old
    /// one `replaced`).
    pub(crate) confirmed: bool,
    /// The sandbox's state, and its live thread's number (`None` for a deleted thread): what the
    /// tunnel identity needs, read in the same snapshot.
    pub(crate) state: String,
    pub(crate) thread_number: Option<i64>,
}

/// Reads the [`Standing`] of `account` for `sandbox`, or `None` for an unknown sandbox. One SQL
/// statement, so the four facts come from one snapshot.
pub(crate) async fn standing(
    tx: &mut Tx,
    account: &str,
    sandbox: &str,
) -> Result<Option<Standing>, Failure> {
    let row = sqlx::query(
        "SELECT s.runner, s.state,
                (SELECT t.number FROM threads.thread t
                 WHERE t.id = s.thread_id AND t.deleted_at IS NULL) AS thread_number,
                COALESCE((SELECT p.retired_at IS NOT NULL FROM threads.runner_profile p
                          WHERE p.name = s.runner), false) AS retired,
                EXISTS (SELECT 1 FROM threads.runner_binding b
                        WHERE b.profile = s.runner AND b.account = $2) AS bound,
                EXISTS (SELECT 1 FROM threads.runner_pairing rp
                        WHERE rp.account_name = $2 AND rp.state = 'confirmed') AS confirmed
         FROM threads.sandbox s WHERE s.id = $1",
    )
    .bind(sandbox)
    .bind(account)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(|row| {
        Ok(Standing {
            runner: row.try_get("runner")?,
            retired: row.try_get("retired")?,
            bound: row.try_get("bound")?,
            confirmed: row.try_get("confirmed")?,
            state: row.try_get("state")?,
            thread_number: row.try_get("thread_number")?,
        })
    })
    .transpose()
}

/// A route that names a sandbox (or a credential's sandbox): the caller must be bound to the
/// profile the sandbox is pinned to. An unknown sandbox is `NotFound`, as the route would say.
///
/// `paired` is true for a request the guard admitted as a **paired** runner's. Such a caller gets
/// `NotFound` for a sandbox of another runner and for one of a retired runner, exactly what an
/// unknown sandbox gets, so sandbox ids cannot be enumerated from a paired machine (ADR-0125 "RS2
/// as built", plan D1). It holds only while the account still has a `confirmed` pairing in the
/// same snapshot: a caller an adoption just replaced keeps `Forbidden`, which its controller does
/// not act on, where a `404` would make its orphan reaper stop machines the new pairing adopted.
/// Every other account (listed control planes, the managed local runner, the Lima runner) keeps
/// `Forbidden`, because their orphan reaper reads `404` as "orphan".
///
/// # Errors
/// `Forbidden`, `NotFound`, `Unavailable`.
pub async fn authorize_sandbox(
    deps: &ThreadsDeps,
    account: &str,
    sandbox: &str,
    paired: bool,
) -> Result<(), InternalError> {
    let cx = system(deps);
    let (account, sandbox) = (account.to_owned(), sandbox.to_owned());
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (account, sandbox) = (account.clone(), sandbox.clone());
        Box::pin(async move {
            let st = standing(tx, &account, &sandbox)
                .await?
                .ok_or_else(|| Failure::from(ThreadsError::NotFound))?;
            // A retired runner's sandboxes are nobody's to report on, and a caller must be bound.
            if st.retired || !st.bound {
                return Err(Failure::from(if paired && st.confirmed {
                    ThreadsError::NotFound
                } else {
                    ThreadsError::Forbidden
                }));
            }
            Ok(())
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    Ok(())
}

/// Binds `account` to `profile` outside a request (the managed local runner, at creation).
///
/// # Errors
/// `Unavailable`.
pub async fn bind_account(
    deps: &ThreadsDeps,
    profile: &str,
    account: &str,
) -> Result<(), ThreadsError> {
    let cx = system(deps);
    let (profile, account) = (profile.to_owned(), account.to_owned());
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (profile, account, now) = (profile.clone(), account.clone(), cx.now());
        Box::pin(async move { bind(tx, &profile, &account, now).await })
    })
    .await
    .map_err(ThreadsError::from)
}
