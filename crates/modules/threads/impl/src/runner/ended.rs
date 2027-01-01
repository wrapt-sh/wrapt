//! A paired runner after a restart: its machine says that the former controller has ended, and the
//! lease need not be waited out (ADR-0117 section 5).
//!
//! A lease protects its owner for [`MAX_OPERATION`](super::lease::MAX_OPERATION) after it ran out,
//! because the core cannot see whether a former owner still runs a provider call. The machine of a
//! paired runner can: `wrapt-sandbox` keeps a lock and a record of its calls in its state folder
//! (`runner::calls` there). This module is the core's side of that, and what it checks itself:
//!
//! * **Who says it.** The confirmed pairing bound to the profile, over the link of that pairing,
//!   with the proof of the machine key. Only a Docker runner: a virtual machine or a cluster goes
//!   on when the computer of the runner restarts.
//! * **Whose lease.** Only the lease of one of the owners the machine names.
//! * **That the owner is really gone.** A copy of the machine has the same key, state folder and
//!   even boot, while the original works on. So the lease must have run out by itself, and must not
//!   have been renewed since the caller took the lock of the state folder. An original that reaches
//!   Wrapt renews with every poll, and keeps its lease.
//!
//! What is released is the time after the lease only. The next poll takes it over by the usual
//! rule, with a new epoch, so a late report of the former owner is stale.

use std::time::Duration;

use sqlx::Row;
use wrapt_core::Timestamp;
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_threads_api::ThreadsError;
use wrapt_threads_api::internal::{RunnerRelease, RunnerReleased, is_own_docker};

use super::{binding, lease};
use crate::sandbox::{InternalError, system};
use crate::service::{Failure, unavailable};
use crate::{SCHEMA, ThreadsDeps};

/// `POST /sandbox/runners/{name}:release` of the paired account `account` with the pairing
/// `pairing`.
///
/// # Errors
/// `RunnerNotBound`, `RunnerRetired`, `Forbidden`, `Unavailable`.
pub(crate) async fn release(
    deps: &ThreadsDeps,
    name: &str,
    body: &RunnerRelease,
    account: &str,
    pairing: uuid::Uuid,
) -> Result<RunnerReleased, InternalError> {
    let cx = system(deps);
    let (name, body, account) = (name.to_owned(), body.clone(), account.to_owned());
    let answer = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (name, body, account, now) = (name.clone(), body.clone(), account.clone(), cx.now());
        Box::pin(async move {
            // The same lock and the same refusals as a poll of this account.
            binding::authorize_claiming(tx, &account, &name, None, false, now).await?;
            if !is_own_computer(tx, pairing).await? {
                return Err(Failure::from(ThreadsError::Forbidden));
            }
            decide(tx, &name, &body, now).await
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    if answer.released {
        tracing::info!(
            profile = %name,
            "the former controller of this runner has ended; its lease is released"
        );
    }
    Ok(answer)
}

/// Whether the machine serves the profile with the Docker daemon of its own computer.
async fn is_own_computer(tx: &mut Tx, pairing: uuid::Uuid) -> Result<bool, Failure> {
    let host: Option<String> = sqlx::query_scalar(
        "SELECT p.config->>'host' FROM threads.runner_pairing r
         JOIN threads.runner_profile p ON p.name = r.profile
         WHERE r.id = $1 AND r.kind = 'docker' AND p.kind = 'docker'",
    )
    .bind(pairing)
    .fetch_optional(&mut **tx)
    .await?
    .flatten();
    Ok(host.as_deref().is_some_and(is_own_docker))
}

async fn decide(
    tx: &mut Tx,
    profile: &str,
    body: &RunnerRelease,
    now: Timestamp,
) -> Result<RunnerReleased, Failure> {
    let refused = RunnerReleased::default();
    let row = sqlx::query(
        "SELECT owner_id, expires_at, renewed_at FROM threads.runner_lease
         WHERE profile = $1 FOR UPDATE",
    )
    .bind(profile)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(refused);
    };
    let held: String = row.try_get("owner_id")?;
    let expires_at: Timestamp = row.try_get("expires_at")?;
    let renewed_at: Timestamp = row.try_get("renewed_at")?;
    if held == body.incarnation || !body.ended.contains(&held) {
        return Ok(refused);
    }
    let locked_for = jiff::SignedDuration::try_from(Duration::from_millis(body.locked_for_ms))
        .map_err(unavailable)?;
    let Ok(locked_at) = now.as_jiff().checked_sub(locked_for) else {
        return Ok(refused);
    };
    if renewed_at.as_jiff() > locked_at {
        tracing::warn!(
            profile,
            "a runner says that its former controller has ended, but that one still renewed its lease; it keeps it"
        );
        note_ended(tx, profile, &body.incarnation, false).await?;
        return Ok(refused);
    }
    let left = expires_at.as_jiff().duration_since(now.as_jiff());
    if left.is_positive() {
        note_ended(tx, profile, &body.incarnation, true).await?;
        return Ok(RunnerReleased {
            released: false,
            wait_ms: u64::try_from(left.as_millis()).ok(),
        });
    }
    lease::release(tx, profile, &held, now).await?;
    Ok(RunnerReleased {
        released: true,
        wait_ms: None,
    })
}

/// Notes for the screens how long the waiting process `owner` really waits: for the lease alone,
/// or also for the calls of its former controller.
async fn note_ended(tx: &mut Tx, profile: &str, owner: &str, ended: bool) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE threads.runner_lease SET waiting_ended = $3
         WHERE profile = $1 AND waiting_owner = $2",
    )
    .bind(profile)
    .bind(owner)
    .bind(ended)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
