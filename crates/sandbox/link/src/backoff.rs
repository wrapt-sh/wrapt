//! The reconnect schedule (D6): 1 s doubling to a cap, ±20 % jitter, reset after a link that
//! lived long enough. Pure: the RNG is injected and nothing sleeps here.

use std::time::Duration;

use rand::Rng;

/// Which cap applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackoffPreset {
    /// A live or pending pairing: cap 60 s.
    Live,
    /// An ended pairing not yet told: cap 10 minutes.
    Ended,
}

/// A reconnect backoff.
#[derive(Debug, Clone)]
pub struct Backoff {
    base: Duration,
    cap: Duration,
    reset_after: Duration,
    attempt: u32,
}

impl Backoff {
    /// The schedule of `preset`: base 1 s, reset after a link of 60 s.
    #[must_use]
    pub fn new(preset: BackoffPreset) -> Self {
        let cap = match preset {
            BackoffPreset::Live => Duration::from_secs(60),
            BackoffPreset::Ended => Duration::from_secs(600),
        };
        Self {
            base: Duration::from_secs(1),
            cap,
            reset_after: Duration::from_secs(60),
            attempt: 0,
        }
    }

    /// A schedule in milliseconds (base, cap and the lifetime that resets it), for tests.
    #[must_use]
    pub fn with_millis(base: u64, cap: u64, reset_after: u64) -> Self {
        Self {
            base: Duration::from_millis(base),
            cap: Duration::from_millis(cap),
            reset_after: Duration::from_millis(reset_after),
            attempt: 0,
        }
    }

    /// The delay before the next attempt: the doubled base up to the cap, times a factor
    /// between 0.8 and 1.2.
    pub fn next_delay<R: Rng + ?Sized>(&mut self, rng: &mut R) -> Duration {
        let doubled = self
            .base
            .checked_mul(1u32.checked_shl(self.attempt.min(30)).unwrap_or(u32::MAX))
            .unwrap_or(self.cap);
        self.attempt = self.attempt.saturating_add(1);
        let nominal = doubled.min(self.cap);
        nominal.mul_f64(rng.gen_range(0.8..=1.2))
    }

    /// Reports how long the last link lived; one that lived long enough resets the schedule.
    pub fn after_link(&mut self, lived: Duration) {
        if lived >= self.reset_after {
            self.attempt = 0;
        }
    }

    /// Starts again from the base.
    pub fn reset(&mut self) {
        self.attempt = 0;
    }
}
