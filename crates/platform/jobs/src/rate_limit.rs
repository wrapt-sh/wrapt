//! Shared rate limits (SV3 D9): token buckets in `jobs.rate_bucket`, so that every process that
//! calls one provider stays under one rate.
//!
//! A bucket holds up to one minute's worth of tokens (`per_minute`) and refills continuously.
//! [`Jobs::rate_limit`] takes one token or says how long until one accrues. Every time comes
//! from the caller's context clock, so tests control it. The call runs in its own short
//! transaction as the `jobs` role; the bucket row's lock serialises concurrent callers.

use std::time::Duration;

use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::{Db, RetryPolicy, retry_tx};

use crate::SCHEMA;
use crate::error::JobsError;
use crate::registry::Jobs;

/// Buckets idle this long are deleted by the purge (one day).
pub const IDLE_RETENTION: jiff::SignedDuration = jiff::SignedDuration::from_hours(24);

/// The answer of [`Jobs::rate_limit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateLimit {
    /// A token was taken; the call may proceed.
    Acquired,
    /// No token is available; one accrues after this long. Callers snooze for it.
    Wait(Duration),
}

const NANOS_PER_MINUTE: f64 = 60.0 * 1_000_000_000.0;

/// The tokens of a bucket after `elapsed_nanos` have passed, capped at `per_minute`.
fn refill(tokens: f64, per_minute: u32, elapsed_nanos: i128) -> f64 {
    let cap = f64::from(per_minute);
    #[allow(clippy::cast_precision_loss)]
    let elapsed = elapsed_nanos.max(0) as f64;
    (tokens + elapsed / NANOS_PER_MINUTE * cap).min(cap)
}

/// The time until a bucket holding `tokens` (< 1) has one token, rounded up to a millisecond.
fn wait_for(tokens: f64, per_minute: u32) -> Duration {
    let minutes = (1.0 - tokens) / f64::from(per_minute);
    let ms = (minutes * 60_000.0).ceil().max(1.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Duration::from_millis(ms as u64)
}

impl Jobs {
    /// Takes one token from the bucket `key` (capacity and rate: `per_minute`), or says how long
    /// to wait. The bucket is created full. A changed `per_minute` takes effect at once.
    ///
    /// Runs in its own transaction as the `jobs` role, with `cx.now()` as the time.
    ///
    /// # Errors
    /// [`JobsError::Invalid`] for an empty `key` or a zero `per_minute`; a database error.
    pub async fn rate_limit(
        &self,
        db: &Db,
        cx: &Ctx,
        key: &str,
        per_minute: u32,
    ) -> Result<RateLimit, JobsError> {
        if key.is_empty() {
            return Err(JobsError::Invalid("the rate limit key is empty".to_owned()));
        }
        if per_minute == 0 {
            return Err(JobsError::Invalid(
                "per_minute must be 1 or more".to_owned(),
            ));
        }
        let rate = i64::from(per_minute);
        let now = cx.now();
        retry_tx(db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            let key = key.to_owned();
            Box::pin(async move {
                sqlx::query!(
                    "INSERT INTO jobs.rate_bucket (key, tokens, per_minute, updated_at) \
                     VALUES ($1, $2, $3, $4) ON CONFLICT (key) DO NOTHING",
                    key,
                    f64::from(per_minute),
                    rate,
                    now,
                )
                .execute(&mut **tx)
                .await?;
                let row = sqlx::query!(
                    "SELECT tokens, updated_at FROM jobs.rate_bucket WHERE key = $1 FOR UPDATE",
                    key,
                )
                .fetch_one(&mut **tx)
                .await?;
                let elapsed = now.as_nanosecond() - row.updated_at.as_nanosecond();
                let tokens = refill(row.tokens, per_minute, elapsed);
                // A clock that moved back (another process) never moves the bucket back.
                let stamp: Timestamp = now.max(row.updated_at);
                let (outcome, left) = if tokens >= 1.0 {
                    (RateLimit::Acquired, tokens - 1.0)
                } else {
                    (RateLimit::Wait(wait_for(tokens, per_minute)), tokens)
                };
                sqlx::query!(
                    "UPDATE jobs.rate_bucket SET tokens = $2, per_minute = $3, updated_at = $4 \
                     WHERE key = $1",
                    key,
                    left,
                    rate,
                    stamp,
                )
                .execute(&mut **tx)
                .await?;
                Ok::<_, JobsError>(outcome)
            })
        })
        .await
    }
}

/// Deletes buckets idle for [`IDLE_RETENTION`]; returns how many went. Called by the purge.
pub(crate) async fn purge_idle(db: &Db, cx: &Ctx) -> Result<u64, JobsError> {
    let before = jiff::Timestamp::checked_sub(cx.now().as_jiff(), IDLE_RETENTION)
        .map(Timestamp::from_jiff)
        .map_err(|_| JobsError::Invalid("the retention is out of range".to_owned()))?;
    retry_tx(db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            let n = sqlx::query!("DELETE FROM jobs.rate_bucket WHERE updated_at < $1", before)
                .execute(&mut **tx)
                .await?
                .rows_affected();
            Ok::<_, JobsError>(n)
        })
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refill_is_proportional_and_capped() {
        assert!((refill(0.0, 60, 30_000_000_000) - 30.0).abs() < 1e-9);
        assert!((refill(50.0, 60, 600_000_000_000) - 60.0).abs() < 1e-9);
        assert!((refill(5.0, 60, -1) - 5.0).abs() < 1e-9);
    }

    #[test]
    fn wait_rounds_up_to_the_next_token() {
        assert_eq!(wait_for(0.0, 60), Duration::from_secs(1));
        assert_eq!(wait_for(0.5, 60), Duration::from_millis(500));
    }
}
