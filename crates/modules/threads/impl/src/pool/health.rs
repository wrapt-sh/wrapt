//! The seat health probe (plan D6): every five minutes (and on demand from the admin screen) each
//! usable bucket's credential is checked at its provider. A refused credential (401 or 403 at a
//! provider API; 401 only at ChatGPT's backend for a Codex ChatGPT login) makes the bucket
//! `unhealthy`, emits `threads.bucket.status_changed` (the Inbox item for administrators follows
//! from the event) and stops new leases; any other failure is recorded as `last_error` and
//! changes no status. A healthy answer clears an `unhealthy` bucket.

use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::{RetryPolicy, retry_tx};
use wrapt_threads_api::{BucketStatus, CredentialType, ThreadsError};

use super::{BucketRow, emit_bucket_status};
use crate::seats::ProbeOutcome;
use crate::service::{Failure, unavailable};
use crate::{SCHEMA, ThreadsDeps};

fn system(deps: &ThreadsDeps) -> Ctx {
    Ctx::system("threads.pool.health", deps.clock.clone())
}

/// Probes one bucket and records the result. A bucket without a credential, or a disabled one,
/// is left alone.
///
/// # Errors
/// [`ThreadsError::NotFound`] for an unknown bucket, [`ThreadsError::SeatStoreUnconfigured`]
/// without a key, [`ThreadsError::Unavailable`] on a store failure.
pub async fn check_bucket(deps: &ThreadsDeps, bucket: Uuid) -> Result<(), ThreadsError> {
    let cx = system(deps);
    // Read the credential, then probe outside any transaction: the network call must not hold a
    // database connection.
    let found = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            let Some(row) = BucketRow::lock(tx, bucket).await? else {
                return Ok::<_, Failure>(None);
            };
            let cred = sqlx::query(
                "SELECT credential_type, ciphertext, nonce FROM threads.pool_credential
                 WHERE bucket_id = $1 AND revoked_at IS NULL",
            )
            .bind(bucket)
            .fetch_optional(&mut **tx)
            .await?;
            Ok(Some((
                row,
                cred.map(|c| {
                    Ok::<_, sqlx::Error>((
                        c.try_get::<String, _>("credential_type")?,
                        c.try_get::<Vec<u8>, _>("ciphertext")?,
                        c.try_get::<Vec<u8>, _>("nonce")?,
                    ))
                })
                .transpose()?,
            )))
        })
    })
    .await
    .map_err(ThreadsError::from)?
    .ok_or(ThreadsError::NotFound)?;
    let (row, cred) = found;
    if row.status == BucketStatus::Disabled {
        return Ok(());
    }
    let Some((ty, ciphertext, nonce)) = cred else {
        return Ok(());
    };
    let credential_type: CredentialType = ty.parse().map_err(|_| unavailable("credential type"))?;
    let secret = deps.seats.open(credential_type, &ciphertext, &nonce)?;
    let outcome = deps
        .probe
        .check(row.provider, credential_type, &secret)
        .await;
    drop(secret);
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let deps = deps.clone();
        let cx = cx.clone();
        let outcome = outcome.clone();
        Box::pin(async move {
            let Some(mut b) = BucketRow::lock(tx, bucket).await? else {
                return Ok::<_, Failure>(());
            };
            let from = b.status;
            let now = cx.now();
            let mut last_error: Option<String> = None;
            match &outcome {
                ProbeOutcome::Healthy => {
                    if b.status == BucketStatus::Unhealthy {
                        b.status = BucketStatus::Ok;
                    }
                }
                ProbeOutcome::Refused => {
                    if b.status != BucketStatus::Disabled {
                        b.status = BucketStatus::Unhealthy;
                    }
                    last_error = Some("The provider refused the credential.".to_owned());
                }
                ProbeOutcome::Failed(message) => {
                    last_error = Some(message.chars().take(500).collect());
                }
            }
            if b.status != from {
                b.version = b.version.next().ok_or_else(|| unavailable("version"))?;
            }
            sqlx::query(
                "UPDATE threads.capacity_bucket SET status = $2, last_error = $3, last_checked_at = $4,
                        version = $5, updated_at = $4 WHERE id = $1",
            )
            .bind(b.id)
            .bind(b.status.as_str())
            .bind(&last_error)
            .bind(now)
            .bind(b.version)
            .execute(&mut **tx)
            .await?;
            if b.status != from {
                emit_bucket_status(&deps, tx, &b, from).await?;
            }
            Ok(())
        })
    })
    .await
    .map_err(ThreadsError::from)
}

/// Probes every bucket that has a credential and is not disabled (the five-minute job). One
/// bucket failing does not stop the others. Returns how many were checked.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the bucket list cannot be read.
pub async fn check_all(deps: &ThreadsDeps) -> Result<usize, ThreadsError> {
    if !deps.seats.configured() {
        return Ok(0);
    }
    let cx = system(deps);
    let ids: Vec<Uuid> = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            Ok::<_, Failure>(
                sqlx::query_scalar(
                    "SELECT b.id FROM threads.capacity_bucket b
                     JOIN threads.pool_credential c ON c.bucket_id = b.id AND c.revoked_at IS NULL
                     WHERE b.status <> 'disabled' AND b.removed_at IS NULL ORDER BY b.label",
                )
                .fetch_all(&mut **tx)
                .await?,
            )
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    let mut checked = 0;
    for id in ids {
        match check_bucket(deps, id).await {
            Ok(()) => checked += 1,
            Err(e) => tracing::warn!(error = %e, "seat probe failed for one bucket"),
        }
    }
    Ok(checked)
}
