//! [`retry_tx`]: run a transaction again after a serialization failure or a deadlock (plan D1).
//!
//! PostgreSQL reports a lost serialization race (`40001`) or a detected deadlock (`40P01`) by
//! aborting one transaction; running the same work again in a new transaction normally succeeds.
//! The helper does that with a bounded, jittered backoff. Any other error, and the last
//! attempt's, is returned unchanged.
//!
//! The closure must be safe to run again: it may not have effects outside its transaction
//! (no HTTP calls, no messages, no writes through another pool).

use std::time::Duration;

use futures_core::future::BoxFuture;
use wrapt_core::Ctx;

use crate::{Db, DbError, Schema, Tx, TxOptions};

/// Errors the retry helper can classify: it retries only when the error is a transient database
/// conflict. Crate error types that wrap [`DbError`] implement this by delegation.
pub trait Transient {
    /// The SQLSTATE (`40001` or `40P01`) when this error is a transient conflict, so the helper
    /// can log it; `None` for every other error.
    fn transient_sqlstate(&self) -> Option<&str>;

    /// Whether running the transaction again can succeed.
    fn is_transient_conflict(&self) -> bool {
        self.transient_sqlstate().is_some()
    }
}

impl Transient for DbError {
    fn transient_sqlstate(&self) -> Option<&str> {
        self.sqlstate()
            .filter(|code| matches!(*code, "40001" | "40P01"))
    }
}

/// How often and how long [`retry_tx`] tries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// The most times the closure runs, the first run included (at least 1).
    pub max_attempts: u32,
    /// The delay before the second attempt, before jitter.
    pub initial: Duration,
    /// No delay is ever longer than this.
    pub max: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 5,
            initial: Duration::from_millis(20),
            max: Duration::from_millis(500),
        }
    }
}

impl RetryPolicy {
    /// The delay after the failed attempt number `attempt` (1-based) without jitter: `initial`
    /// doubled for every earlier failure, never above `max`. Saturating; never panics.
    #[must_use]
    pub fn base_delay(&self, attempt: u32) -> Duration {
        let doublings = attempt.saturating_sub(1).min(32);
        self.initial
            .saturating_mul(1_u32.checked_shl(doublings).unwrap_or(u32::MAX))
            .min(self.max)
    }

    /// [`base_delay`](Self::base_delay) with jitter: `jitter` in `[-1, 1]` (clamped) scales the
    /// delay by `1 + 0.5 * jitter`, and the result never exceeds `max`.
    #[must_use]
    pub fn delay(&self, attempt: u32, jitter: f64) -> Duration {
        let jitter = if jitter.is_finite() {
            jitter.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        self.base_delay(attempt)
            .mul_f64(1.0 + 0.5 * jitter)
            .min(self.max)
    }
}

/// Runs `work` in a transaction of `schema` and commits; on a transient conflict (in the closure
/// or at commit) runs it again in a new transaction, as [`RetryPolicy`] says.
///
/// # Errors
/// The closure's error, or a [`DbError`] from beginning or committing, converted into `E`.
/// A transient conflict is returned only after the last attempt.
pub async fn retry_tx<T, E, F>(
    db: &Db,
    schema: Schema,
    cx: &Ctx,
    policy: &RetryPolicy,
    work: F,
) -> Result<T, E>
where
    F: for<'t> FnMut(&'t mut Tx) -> BoxFuture<'t, Result<T, E>>,
    E: From<DbError> + Transient,
{
    retry_tx_with(db, schema, cx, TxOptions::default(), policy, work).await
}

/// [`retry_tx`] with per-transaction [`TxOptions`].
///
/// # Errors
/// As for [`retry_tx`].
pub async fn retry_tx_with<T, E, F>(
    db: &Db,
    schema: Schema,
    cx: &Ctx,
    opts: TxOptions,
    policy: &RetryPolicy,
    mut work: F,
) -> Result<T, E>
where
    F: for<'t> FnMut(&'t mut Tx) -> BoxFuture<'t, Result<T, E>>,
    E: From<DbError> + Transient,
{
    let max_attempts = policy.max_attempts.max(1);
    let mut attempt = 1_u32;
    loop {
        let outcome: Result<T, E> = async {
            let mut tx = Tx::begin_with(db, schema.clone(), cx, opts).await?;
            let value = work(&mut tx).await?;
            tx.commit().await?;
            Ok(value)
        }
        .await;
        match outcome {
            Err(error) if attempt < max_attempts && error.is_transient_conflict() => {
                tracing::warn!(
                    sqlstate = error.transient_sqlstate().unwrap_or(""),
                    attempt,
                    max_attempts,
                    schema = schema.name(),
                    "transaction hit a transient conflict; running it again"
                );
                tokio::time::sleep(policy.delay(attempt, fastrand::f64().mul_add(2.0, -1.0))).await;
                attempt += 1;
            }
            other => return other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn the_default_policy_is_five_attempts_from_twenty_to_five_hundred_milliseconds() {
        let p = RetryPolicy::default();
        assert_eq!(p.max_attempts, 5);
        assert_eq!(p.initial, Duration::from_millis(20));
        assert_eq!(p.max, Duration::from_millis(500));
        assert_eq!(p.base_delay(1), Duration::from_millis(20));
        assert_eq!(p.base_delay(2), Duration::from_millis(40));
        assert_eq!(p.base_delay(5), Duration::from_millis(320));
        assert_eq!(p.base_delay(6), Duration::from_millis(500));
    }

    #[test]
    fn db_errors_report_their_transient_sqlstate() {
        let e = |code: &str| DbError::Internal {
            sqlstate: Some(code.to_owned()),
            error: sqlx::Error::RowNotFound,
        };
        assert_eq!(e("40001").transient_sqlstate(), Some("40001"));
        assert_eq!(e("40P01").transient_sqlstate(), Some("40P01"));
        assert_eq!(e("23505").transient_sqlstate(), None);
        assert!(!Transient::is_transient_conflict(&DbError::NotFound));
    }

    proptest! {
        #[test]
        fn delays_stay_within_the_maximum_and_the_base_never_shrinks(
            attempt in 0_u32..=u32::MAX,
            jitter in -2.0_f64..2.0,
            initial_ms in 0_u64..2_000,
            max_ms in 0_u64..10_000,
        ) {
            let p = RetryPolicy {
                max_attempts: 5,
                initial: Duration::from_millis(initial_ms),
                max: Duration::from_millis(max_ms),
            };
            prop_assert!(p.delay(attempt, jitter) <= p.max);
            prop_assert!(p.base_delay(attempt) <= p.max);
            prop_assert!(p.base_delay(attempt) <= p.base_delay(attempt.saturating_add(1)));
        }

        #[test]
        fn non_finite_jitter_is_harmless(attempt in 0_u32..100) {
            let p = RetryPolicy::default();
            for j in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
                prop_assert!(p.delay(attempt, j) <= p.max);
            }
        }
    }
}
