//! The sign-in throttle (ADR-0120 section 3). Counters are keyed by the SHA-256 of
//! `"acct:" + lowercase email` or `"ip:" + address`, never by the clear value. After 5 consecutive
//! failures of an account key (20 for an IP key) the key is locked for a minute; each further failure
//! doubles the lock, capped at 15 minutes. A success clears the account key. A lock is never
//! permanent, and rows nobody touched for 24 hours are pruned by the token sweep.
//!
//! Every function takes the caller's transaction, so a failure recorded together with other
//! writes commits or rolls back with them.

use std::sync::Arc;

use wrapt_core::Clock;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::IdentityError;
use crate::secrets::{plus, sha256};

/// Consecutive failures of an account key before it locks.
pub const ACCOUNT_THRESHOLD: i64 = 5;
/// Consecutive failures of an IP key before it locks.
pub const IP_THRESHOLD: i64 = 20;
/// Reset requests that issue a token before the reset key locks.
pub const RESET_THRESHOLD: i64 = 5;
/// Sign-up requests that may mail before the address key locks (OS6d).
pub const SIGNUP_THRESHOLD: i64 = 3;
/// Sign-up requests from one IP before its key locks (OS6d).
pub const SIGNUP_IP_THRESHOLD: i64 = 20;
/// Magic-link requests that may issue a link before the address key locks (OS6i).
pub const MAGIC_THRESHOLD: i64 = 5;
/// Magic-link requests from one IP before its key locks (OS6i).
pub const MAGIC_IP_THRESHOLD: i64 = 20;
/// The first lock, in seconds.
const FIRST_LOCK_SECS: i64 = 60;
/// The longest lock, in seconds.
const MAX_LOCK_SECS: i64 = 15 * 60;

/// What a throttle counter holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThrottleState {
    /// Consecutive failures counted.
    pub failures: i64,
    /// When the lock ends, if the key is locked now.
    pub locked_until: Option<Timestamp>,
}

/// A throttle counter's key: the hash of what is counted, and how many failures lock it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThrottleKey {
    hash: [u8; 32],
    threshold: i64,
}

impl ThrottleKey {
    /// The per-account key of `email` (trimmed, lowercase).
    #[must_use]
    pub fn account(email: &str) -> Self {
        Self {
            hash: sha256(format!("acct:{}", email.trim().to_lowercase()).as_bytes()),
            threshold: ACCOUNT_THRESHOLD,
        }
    }

    /// The per-account key of reset requests for `email` (trimmed, lowercase). It counts the
    /// requests that would issue a token, not failures, and is independent of the sign-in key, so
    /// a person locked out of sign-in can still recover.
    #[must_use]
    pub fn reset(email: &str) -> Self {
        Self {
            hash: sha256(format!("reset:{}", email.trim().to_lowercase()).as_bytes()),
            threshold: RESET_THRESHOLD,
        }
    }

    /// The sign-up key of `email` (trimmed, lowercase): counts requests, locks after
    /// [`SIGNUP_THRESHOLD`] (OS6d). Independent of every sign-in key.
    #[must_use]
    pub fn signup(email: &str) -> Self {
        Self {
            hash: sha256(format!("signup:{}", email.trim().to_lowercase()).as_bytes()),
            threshold: SIGNUP_THRESHOLD,
        }
    }

    /// The sign-up key of `ip`: counts requests and wrong confirmation tokens, locks after
    /// [`SIGNUP_IP_THRESHOLD`] (OS6d).
    #[must_use]
    pub fn signup_ip(ip: &str) -> Self {
        Self {
            hash: sha256(format!("signup-ip:{ip}").as_bytes()),
            threshold: SIGNUP_IP_THRESHOLD,
        }
    }

    /// The magic-link key of `email` (trimmed, lowercase): counts requests, locks after
    /// [`MAGIC_THRESHOLD`] (OS6i). Independent of the sign-in and reset keys.
    #[must_use]
    pub fn magic(email: &str) -> Self {
        Self {
            hash: sha256(format!("magic:{}", email.trim().to_lowercase()).as_bytes()),
            threshold: MAGIC_THRESHOLD,
        }
    }

    /// The magic-link key of `ip`: counts requests and unknown or wrong-browser confirmations,
    /// locks after [`MAGIC_IP_THRESHOLD`] (OS6i).
    #[must_use]
    pub fn magic_ip(ip: &str) -> Self {
        Self {
            hash: sha256(format!("magic-ip:{ip}").as_bytes()),
            threshold: MAGIC_IP_THRESHOLD,
        }
    }

    /// The per-IP key of `ip` (its text form).
    #[must_use]
    pub fn ip(ip: &str) -> Self {
        Self {
            hash: sha256(format!("ip:{ip}").as_bytes()),
            threshold: IP_THRESHOLD,
        }
    }
}

/// The throttle functions, bound to the identity clock. Get one from `Identity::throttle`.
#[derive(Clone)]
pub struct Throttle {
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for Throttle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Throttle").finish_non_exhaustive()
    }
}

/// The lock a failure count earns: 60 seconds at the threshold, doubling, capped.
fn lock_secs(failures: i64, threshold: i64) -> i64 {
    let doublings = u32::try_from(failures - threshold).unwrap_or(0).min(10);
    (FIRST_LOCK_SECS << doublings).min(MAX_LOCK_SECS)
}

impl Throttle {
    pub(crate) fn new(clock: Arc<dyn Clock>) -> Self {
        Self { clock }
    }

    /// When `key`'s lock ends, or `None` when it is not locked now.
    ///
    /// # Errors
    /// A database failure.
    pub async fn locked_until(
        &self,
        tx: &mut Tx,
        key: &ThrottleKey,
    ) -> Result<Option<Timestamp>, IdentityError> {
        let until: Option<Option<Timestamp>> = sqlx::query_scalar(
            "SELECT locked_until FROM identity.auth_throttle WHERE key_hash = $1",
        )
        .bind(key.hash.as_slice())
        .fetch_optional(&mut **tx)
        .await?;
        let now = self.clock.now();
        Ok(until.flatten().filter(|u| *u > now))
    }

    /// Counts one failure of `key` and locks it when the count reaches its threshold. The row is
    /// locked by the upsert for the rest of the transaction, so concurrent failures serialize.
    ///
    /// # Errors
    /// A database failure.
    pub async fn record_failure(
        &self,
        tx: &mut Tx,
        key: &ThrottleKey,
    ) -> Result<ThrottleState, IdentityError> {
        let now = self.clock.now();
        let failures: i64 = sqlx::query_scalar(
            "INSERT INTO identity.auth_throttle (key_hash, failures, locked_until, updated_at) \
             VALUES ($1, 1, NULL, $2) \
             ON CONFLICT (key_hash) DO UPDATE \
             SET failures = identity.auth_throttle.failures + 1, updated_at = $2 \
             RETURNING failures",
        )
        .bind(key.hash.as_slice())
        .bind(now)
        .fetch_one(&mut **tx)
        .await?;
        if failures < key.threshold {
            return Ok(ThrottleState {
                failures,
                locked_until: None,
            });
        }
        let until = plus(now, lock_secs(failures, key.threshold));
        sqlx::query("UPDATE identity.auth_throttle SET locked_until = $2 WHERE key_hash = $1")
            .bind(key.hash.as_slice())
            .bind(until)
            .execute(&mut **tx)
            .await?;
        Ok(ThrottleState {
            failures,
            locked_until: Some(until),
        })
    }

    /// Counts one admitted attempt of `key` (a reset request that would issue a token) and
    /// reports whether it is admitted. A key that is locked now admits nothing and counts nothing;
    /// otherwise the attempt is counted and the key locks when the count reaches its threshold
    /// (so the attempt that reaches it is still admitted, and the next one is not). The row is
    /// created and locked `FOR UPDATE`, so concurrent attempts serialize.
    ///
    /// # Errors
    /// A database failure.
    pub async fn admit(&self, tx: &mut Tx, key: &ThrottleKey) -> Result<bool, IdentityError> {
        let now = self.clock.now();
        sqlx::query(
            "INSERT INTO identity.auth_throttle (key_hash, failures, locked_until, updated_at) \
             VALUES ($1, 0, NULL, $2) ON CONFLICT (key_hash) DO NOTHING",
        )
        .bind(key.hash.as_slice())
        .bind(now)
        .execute(&mut **tx)
        .await?;
        let (failures, locked_until): (i64, Option<Timestamp>) = sqlx::query_as(
            "SELECT failures, locked_until FROM identity.auth_throttle \
             WHERE key_hash = $1 FOR UPDATE",
        )
        .bind(key.hash.as_slice())
        .fetch_one(&mut **tx)
        .await?;
        if locked_until.is_some_and(|u| u > now) {
            return Ok(false);
        }
        let failures = failures + 1;
        let until =
            (failures >= key.threshold).then(|| plus(now, lock_secs(failures, key.threshold)));
        sqlx::query(
            "UPDATE identity.auth_throttle \
             SET failures = $2, locked_until = $3, updated_at = $4 WHERE key_hash = $1",
        )
        .bind(key.hash.as_slice())
        .bind(failures)
        .bind(until)
        .bind(now)
        .execute(&mut **tx)
        .await?;
        Ok(true)
    }

    /// Forgets `key`: a success (account key) or a reset.
    ///
    /// # Errors
    /// A database failure.
    pub async fn clear(&self, tx: &mut Tx, key: &ThrottleKey) -> Result<(), IdentityError> {
        sqlx::query("DELETE FROM identity.auth_throttle WHERE key_hash = $1")
            .bind(key.hash.as_slice())
            .execute(&mut **tx)
            .await?;
        Ok(())
    }
}
