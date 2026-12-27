//! The GitHub token reconcile behind the job `threads.github_tokens` (threads-token-revocation,
//! ADR-0057 control 6).
//!
//! Integrations tracks every GitHub installation token minted for a thread (the holder is the
//! thread key). Each minute this reads one summary per holder and, from the thread's state:
//!
//! * the thread has ended (`done`, `failed`) or no longer exists: every live token is revoked
//!   (`thread_ended`);
//! * the thread has gained a restricted class and holds tokens minted without the public-write
//!   block: those are revoked (`class_gained`);
//! * otherwise nothing.
//!
//! The decision is state-based and idempotent, so every path that raises classes or ends a thread
//! is covered without a hook, and a crash between a commit and a call is caught on the next run.
//!
//! Then the push: a thread with a driver whose sandbox announces both `refresh_credentials_v1`
//! (the guest) and `relay_refresh_credentials_v1` (the control plane) gets one
//! `refresh_credentials` driver command when a revocation of one of its tokens was requested or
//! completed after its last such command, so the guest drops a pending token within about a
//! minute and takes a new one as soon as the revocation succeeds.

use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_integrations_api::{RevokeReason, RevokeThreadTokens, ThreadTokens};
use wrapt_threads_api::{
    DriverCommandKind, ThreadsError,
    internal::{CAPABILITY_REFRESH_CREDENTIALS_V1, CAPABILITY_RELAY_REFRESH_CREDENTIALS_V1},
};

use crate::repo::{self, Which};
use crate::service::{Failure, Service};
use crate::{SCHEMA, ThreadsDeps};

/// What one run did, for tests and logs.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Reconciled {
    /// Revocation calls made.
    pub revocations: usize,
    /// `refresh_credentials` commands queued.
    pub refreshes: usize,
}

/// The thread behind a holder key, as far as this job cares.
enum Holder {
    /// No such thread (or deleted).
    Gone,
    Found {
        id: Uuid,
        ended: bool,
        restricted: bool,
        has_driver: bool,
    },
}

/// Revokes what must be revoked and pushes `refresh_credentials` where it is due.
///
/// # Errors
/// `Unavailable` when integrations cannot list the tracked tokens. A failure for one thread is
/// logged and left for the next run.
pub async fn reconcile(deps: &ThreadsDeps) -> Result<Reconciled, ThreadsError> {
    let cx = Ctx::system("threads.github_tokens", deps.clock.clone());
    let summaries = deps.github.thread_tokens(&cx).await.map_err(|error| {
        tracing::warn!(%error, "the tracked GitHub tokens could not be listed");
        ThreadsError::Unavailable
    })?;
    let mut done = Reconciled::default();
    for summary in summaries {
        if let Err(error) = one(deps, &cx, &summary, &mut done).await {
            tracing::warn!(%error, thread = %summary.purpose, "GitHub tokens of a thread could not be reconciled");
        }
    }
    Ok(done)
}

async fn one(
    deps: &ThreadsDeps,
    cx: &Ctx,
    summary: &ThreadTokens,
    done: &mut Reconciled,
) -> Result<(), ThreadsError> {
    let holder = holder(deps, cx, &summary.purpose).await?;
    let revoke = match &holder {
        Holder::Gone if summary.live > 0 => Some((false, RevokeReason::ThreadEnded)),
        Holder::Found { ended: true, .. } if summary.live > 0 => {
            Some((false, RevokeReason::ThreadEnded))
        }
        Holder::Found {
            ended: false,
            restricted: true,
            ..
        } if summary.live_unrestricted > 0 => Some((true, RevokeReason::ClassGained)),
        _ => None,
    };
    let mut changed_at = summary.last_change_at;
    if let Some((only_unrestricted, reason)) = revoke {
        let outcome = deps
            .github
            .revoke_thread_tokens(
                cx,
                &RevokeThreadTokens {
                    purpose: summary.purpose.clone(),
                    only_unrestricted,
                    reason,
                },
            )
            .await
            .map_err(|error| {
                tracing::warn!(%error, thread = %summary.purpose, "GitHub tokens could not be revoked");
                ThreadsError::Unavailable
            })?;
        done.revocations += 1;
        if outcome.requested > 0 || outcome.revoked > 0 {
            // Read after the call: the command's `created_at` is then never earlier than the
            // revocation, so the next run does not push again for the same change.
            changed_at = changed_at.max(Some(cx.now()));
        }
    }
    if let Some(changed_at) = changed_at
        && let Holder::Found {
            id,
            has_driver: true,
            ..
        } = &holder
        && push(deps, cx, *id, changed_at).await?
    {
        done.refreshes += 1;
    }
    Ok(())
}

async fn holder(deps: &ThreadsDeps, cx: &Ctx, key: &str) -> Result<Holder, ThreadsError> {
    let Some(Which::Number(number)) = repo::parse_key(key) else {
        return Ok(Holder::Gone);
    };
    retry_tx(&deps.db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            Ok::<_, Failure>(
                match repo::read_system(tx, Which::Number(number), false).await {
                    Ok(row) => Holder::Found {
                        id: row.id,
                        ended: row.status.is_terminal(),
                        restricted: !row.class_set()?.is_empty(),
                        has_driver: row.status.has_driver(),
                    },
                    Err(ThreadsError::NotFound) => Holder::Gone,
                    Err(error) => return Err(error.into()),
                },
            )
        })
    })
    .await
    .map_err(ThreadsError::from)
}

/// Queues one `refresh_credentials` command when `changed_at` is later than the thread's last one
/// and its sandbox declares both capabilities. Returns whether it queued one.
async fn push(
    deps: &ThreadsDeps,
    cx: &Ctx,
    thread: Uuid,
    changed_at: Timestamp,
) -> Result<bool, ThreadsError> {
    let service = Service::new(deps.clone());
    retry_tx(&deps.db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
        let service = service.clone();
        let cx = cx.clone();
        Box::pin(async move {
            // The lock keeps two runs from both pushing for the same change.
            let row = match repo::read_system(tx, Which::Id(thread), true).await {
                Ok(row) => row,
                Err(ThreadsError::NotFound) => return Ok(false),
                Err(error) => return Err(error.into()),
            };
            if !row.status.has_driver() || !declares_both(tx, thread).await? {
                return Ok(false);
            }
            let last: Option<Timestamp> = sqlx::query_scalar(
                "SELECT max(created_at) FROM threads.driver_command
                 WHERE thread_id = $1 AND kind = 'refresh_credentials'",
            )
            .bind(thread)
            .fetch_one(&mut **tx)
            .await?;
            if last.is_some_and(|last| changed_at <= last) {
                return Ok(false);
            }
            service
                .enqueue_driver_command(
                    tx,
                    &cx,
                    thread,
                    DriverCommandKind::RefreshCredentials,
                    &serde_json::json!({}),
                )
                .await?;
            Ok::<_, Failure>(true)
        })
    })
    .await
    .map_err(ThreadsError::from)
}

/// Whether the stored machine record lists both the guest's and the control plane's capability.
async fn declares_both(tx: &mut Tx, thread: Uuid) -> Result<bool, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT COALESCE(machine -> 'capabilities' ? $2 AND machine -> 'capabilities' ? $3, false)
         FROM threads.sandbox WHERE thread_id = $1",
    )
    .bind(thread)
    .bind(CAPABILITY_REFRESH_CREDENTIALS_V1)
    .bind(CAPABILITY_RELAY_REFRESH_CREDENTIALS_V1)
    .fetch_optional(&mut **tx)
    .await?
    .unwrap_or(false))
}
