//! The per-key rate limiter (plan DT3 D6): a `governor` direct limiter per key, consulted only
//! while the queue is above half full. The allowed rate is `max(2,000/s, 3 x the property's
//! trailing seven-day peak)`.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, PoisonError};

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use governor::clock::Clock;
use governor::middleware::NoOpMiddleware;
use governor::state::{InMemoryState, NotKeyed};
use governor::{Quota, RateLimiter};

/// The floor of the allowed rate, events per second.
pub const MIN_RATE_PER_SECOND: u32 = 2_000;

/// The most keys tracked; beyond it the table is reset (keys are validated before they get here,
/// so this only bounds memory).
const MAX_KEYS: usize = 10_000;

/// The allowed events per second for a property whose trailing peak is `peak_per_second`.
#[must_use]
pub fn allowed_rate(peak_per_second: f64) -> u32 {
    let from_peak = if peak_per_second.is_finite() && peak_per_second > 0.0 {
        // The value is positive and clamped to the u32 range first.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let capped = (3.0 * peak_per_second).ceil().min(f64::from(u32::MAX)) as u32;
        capped
    } else {
        0
    };
    from_peak.max(MIN_RATE_PER_SECOND)
}

/// The limiters' time source: the monotonic clock in production, a hand-moved one in tests (so a
/// test does not depend on how fast the machine runs).
#[derive(Debug, Clone)]
pub struct LimiterClock(Source);

#[derive(Debug, Clone)]
enum Source {
    Real(Instant),
    Manual(Arc<AtomicU64>),
}

impl LimiterClock {
    /// The monotonic clock.
    #[must_use]
    pub fn real() -> Self {
        Self(Source::Real(Instant::now()))
    }

    /// A clock that stands still until [`LimiterClock::advance`] moves it.
    #[must_use]
    pub fn manual() -> Self {
        Self(Source::Manual(Arc::new(AtomicU64::new(0))))
    }

    /// Moves a manual clock forward; a real clock ignores it.
    pub fn advance(&self, by: Duration) {
        if let Source::Manual(nanos) = &self.0 {
            let by = u64::try_from(by.as_nanos()).unwrap_or(u64::MAX);
            nanos.fetch_add(by, Ordering::SeqCst);
        }
    }
}

impl Default for LimiterClock {
    fn default() -> Self {
        Self::real()
    }
}

impl Clock for LimiterClock {
    type Instant = Duration;

    fn now(&self) -> Duration {
        match &self.0 {
            Source::Real(start) => start.elapsed(),
            Source::Manual(nanos) => Duration::from_nanos(nanos.load(Ordering::SeqCst)),
        }
    }
}

type Limiter = RateLimiter<NotKeyed, InMemoryState, LimiterClock, NoOpMiddleware<Duration>>;

/// Direct limiters by key.
#[derive(Default)]
pub struct KeyLimiters {
    clock: LimiterClock,
    map: Mutex<HashMap<String, (u32, Arc<Limiter>)>>,
}

impl std::fmt::Debug for KeyLimiters {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyLimiters").finish_non_exhaustive()
    }
}

impl KeyLimiters {
    /// Limiters on `clock`.
    #[must_use]
    pub fn with_clock(clock: LimiterClock) -> Self {
        Self {
            clock,
            map: Mutex::default(),
        }
    }

    /// Takes `events` of `key`'s budget at `rate` per second; false when the key is over it.
    /// A request larger than one second's budget is charged the whole budget.
    pub fn check(&self, key: &str, rate: u32, events: u32) -> bool {
        let rate = rate.max(1);
        let limiter = {
            let mut map = self.map.lock().unwrap_or_else(PoisonError::into_inner);
            if map.len() >= MAX_KEYS && !map.contains_key(key) {
                map.clear();
            }
            let clock = self.clock.clone();
            let entry = map.entry(key.to_owned()).or_insert_with(|| {
                (
                    rate,
                    Arc::new(RateLimiter::direct_with_clock(quota(rate), clock.clone())),
                )
            });
            if entry.0 != rate {
                *entry = (
                    rate,
                    Arc::new(RateLimiter::direct_with_clock(quota(rate), clock)),
                );
            }
            Arc::clone(&entry.1)
        };
        let n = events.clamp(1, rate);
        let Some(n) = NonZeroU32::new(n) else {
            return true;
        };
        matches!(limiter.check_n(n), Ok(Ok(())))
    }
}

fn quota(rate: u32) -> Quota {
    // `rate` is at least 1.
    Quota::per_second(NonZeroU32::new(rate).unwrap_or(NonZeroU32::MIN))
}
