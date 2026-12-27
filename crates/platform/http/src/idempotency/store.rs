//! The `api.idempotency` table (plan D10): claim, complete, release and purge.
//!
//! Every function runs in its own `harness_api` transaction with the time the caller read from
//! the injected clock. Completion and release are guarded by `attempt`, so a late original
//! cannot touch a row that was taken over.

use std::time::Duration;

use jiff::SignedDuration;
use serde_json::Value;
use sqlx::{query, query_scalar};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::{ManualClock, Timestamp};
use wrapt_db::{Db, DbError, Tx};

use crate::SCHEMA;

/// An `in_progress` row last updated this long ago is treated as abandoned.
pub(crate) const ABANDONED_AFTER: Duration = Duration::from_secs(60);

/// How long a key is kept.
const TTL: SignedDuration = SignedDuration::from_hours(24);

/// A bound on claim attempts when concurrent deletes keep removing the row between our steps.
const CLAIM_ATTEMPTS: u32 = 4;

/// What a caller claims.
pub(crate) struct Claim<'a> {
    pub(crate) principal: Uuid,
    pub(crate) key: &'a str,
    pub(crate) method: &'a str,
    pub(crate) path: &'a str,
    pub(crate) hash: &'a [u8],
    pub(crate) fingerprint: &'a str,
    pub(crate) now: Timestamp,
}

/// A completed row.
#[derive(Debug, Clone)]
pub(crate) struct Stored {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) status: u16,
    pub(crate) response: Value,
    pub(crate) resource_ids: Vec<Uuid>,
    pub(crate) access_fingerprint: String,
}

/// The result of [`claim`].
#[derive(Debug)]
pub(crate) enum Claimed {
    /// This request owns the key; the value is its `attempt`.
    Proceed(Uuid),
    /// Another request with the key is still running.
    InProgress,
    /// The key was used with a different request.
    Reused,
    /// The same request completed before.
    Completed(Stored),
}

fn expiry(now: Timestamp) -> Result<Timestamp, DbError> {
    now.as_jiff()
        .checked_add(TTL)
        .map(Timestamp::from_jiff)
        .map_err(|_| DbError::Internal {
            sqlstate: None,
            error: sqlx::Error::Protocol("the idempotency expiry is out of range".into()),
        })
}

/// Claims `claim.key` for `claim.principal`, or reports why it cannot.
pub(crate) async fn claim(db: &Db, cx: &Ctx, claim: &Claim<'_>) -> Result<Claimed, DbError> {
    let expires = expiry(claim.now)?;
    for _ in 0..CLAIM_ATTEMPTS {
        let attempt = Uuid::now_v7();
        let mut tx = Tx::begin(db, SCHEMA, cx).await?;
        let inserted = query_scalar!(
            "INSERT INTO api.idempotency (principal_id, key, method, path, request_hash, state, \
             attempt, access_fingerprint, created_at, updated_at, expires_at) \
             VALUES ($1, $2, $3, $4, $5, 'in_progress', $6, $7, $8, $8, $9) \
             ON CONFLICT (principal_id, key) DO NOTHING RETURNING attempt",
            claim.principal,
            claim.key,
            claim.method,
            claim.path,
            claim.hash,
            attempt,
            claim.fingerprint,
            claim.now,
            expires,
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(DbError::from_sqlx)?;
        if inserted.is_some() {
            tx.commit().await?;
            return Ok(Claimed::Proceed(attempt));
        }

        let existing = query!(
            "SELECT method, path, request_hash, state, attempt, access_fingerprint, status, \
             response, resource_ids, updated_at, expires_at \
             FROM api.idempotency WHERE principal_id = $1 AND key = $2 FOR UPDATE",
            claim.principal,
            claim.key,
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(DbError::from_sqlx)?;
        let Some(row) = existing else {
            // Deleted between our insert and our read: try again.
            tx.rollback().await?;
            continue;
        };

        let abandoned_before = claim
            .now
            .as_jiff()
            .checked_sub(SignedDuration::try_from(ABANDONED_AFTER).unwrap_or(SignedDuration::MAX))
            .map(Timestamp::from_jiff)
            .ok();
        if row.expires_at > claim.now {
            if row.request_hash != claim.hash {
                tx.rollback().await?;
                return Ok(Claimed::Reused);
            }
            if row.state == "in_progress" {
                if !abandoned_before.is_some_and(|before| row.updated_at <= before) {
                    tx.rollback().await?;
                    return Ok(Claimed::InProgress);
                }
            } else {
                let stored = Stored {
                    method: row.method,
                    path: row.path,
                    status: row
                        .status
                        .and_then(|s| u16::try_from(s).ok())
                        .unwrap_or(500),
                    response: row.response.unwrap_or(Value::Null),
                    resource_ids: row.resource_ids,
                    access_fingerprint: row.access_fingerprint,
                };
                tx.rollback().await?;
                return Ok(Claimed::Completed(stored));
            }
        }

        // Expired rows are replaced and abandoned ones taken over: the same statement, guarded
        // by the attempt we read so two takers cannot both win.
        let taken = query!(
            "UPDATE api.idempotency SET method = $3, path = $4, request_hash = $5, \
             state = 'in_progress', attempt = $6, access_fingerprint = $7, status = NULL, \
             response = NULL, resource_ids = '{}', created_at = $8, updated_at = $8, \
             expires_at = $9 \
             WHERE principal_id = $1 AND key = $2 AND attempt = $10",
            claim.principal,
            claim.key,
            claim.method,
            claim.path,
            claim.hash,
            attempt,
            claim.fingerprint,
            claim.now,
            expires,
            row.attempt,
        )
        .execute(&mut *tx)
        .await
        .map_err(DbError::from_sqlx)?;
        if taken.rows_affected() == 1 {
            tx.commit().await?;
            return Ok(Claimed::Proceed(attempt));
        }
        tx.rollback().await?;
    }
    Ok(Claimed::InProgress)
}

/// The row an attempt owns.
pub(crate) struct Owned<'a> {
    pub(crate) principal: Uuid,
    pub(crate) key: &'a str,
    pub(crate) attempt: Uuid,
}

/// What to store when an attempt finishes.
pub(crate) struct Outcome<'a> {
    pub(crate) status: u16,
    pub(crate) response: &'a Value,
    pub(crate) resource_ids: &'a [Uuid],
}

/// Stores the outcome of `owned.attempt`. Returns whether that attempt still owned the row.
pub(crate) async fn complete(
    db: &Db,
    cx: &Ctx,
    owned: &Owned<'_>,
    outcome: &Outcome<'_>,
    now: Timestamp,
) -> Result<bool, DbError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let done = query!(
        "UPDATE api.idempotency SET state = 'completed', status = $4, response = $5, \
         resource_ids = $6, updated_at = $7, expires_at = created_at + interval '24 hours' \
         WHERE principal_id = $1 AND key = $2 AND attempt = $3",
        owned.principal,
        owned.key,
        owned.attempt,
        i64::from(outcome.status),
        outcome.response,
        outcome.resource_ids,
        now,
    )
    .execute(&mut *tx)
    .await
    .map_err(DbError::from_sqlx)?;
    tx.commit().await?;
    Ok(done.rows_affected() == 1)
}

/// Deletes the row of `owned.attempt` so the client can retry at once.
pub(crate) async fn release(db: &Db, cx: &Ctx, owned: &Owned<'_>) -> Result<(), DbError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    query!(
        "DELETE FROM api.idempotency WHERE principal_id = $1 AND key = $2 AND attempt = $3",
        owned.principal,
        owned.key,
        owned.attempt,
    )
    .execute(&mut *tx)
    .await
    .map_err(DbError::from_sqlx)?;
    tx.commit().await
}

/// See [`super::purge_expired`].
pub(crate) async fn purge_expired(db: &Db, now: Timestamp, batch: u32) -> Result<u64, DbError> {
    let clock = std::sync::Arc::new(ManualClock::new(now));
    let cx = Ctx::system("wrapt-http", clock);
    let mut tx = Tx::begin(db, SCHEMA, &cx).await?;
    let deleted = query!(
        "DELETE FROM api.idempotency WHERE (principal_id, key) IN ( \
         SELECT principal_id, key FROM api.idempotency WHERE expires_at <= $1 \
         ORDER BY expires_at LIMIT $2)",
        now,
        i64::from(batch),
    )
    .execute(&mut *tx)
    .await
    .map_err(DbError::from_sqlx)?;
    tx.commit().await?;
    Ok(deleted.rows_affected())
}
