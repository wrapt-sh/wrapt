//! Test support behind the `fake` feature: the deterministic fake Stripe ([`FakeStripe`]), the
//! fictional fixtures ([`Fixtures`]) and the clock that lets paused Tokio time drive everything
//! time-based.

mod fixtures;
mod server;
mod store;

pub use fixtures::{ACACIA_FILES, EVENT_FILES, Fixtures};
pub use server::{DEFAULT_CREATED_AT, DEFAULT_KEY, FakeConfig, FakeStripe, Fault, RequestRecord};

use jiff::SignedDuration;
use wrapt_core::time::{Clock, Timestamp};

/// A [`Clock`] that is `start` plus the Tokio time elapsed since it was created, so
/// `#[tokio::test(start_paused = true)]` moves the clock and the sleeps together (D9: one clock
/// for windows, cooldown, smoothing and retry sleeps).
#[derive(Debug)]
pub struct TokioClock {
    start: Timestamp,
    origin: tokio::time::Instant,
}

impl TokioClock {
    /// A clock that reads `start` now.
    #[must_use]
    pub fn new(start: Timestamp) -> Self {
        Self {
            start,
            origin: tokio::time::Instant::now(),
        }
    }
}

impl Clock for TokioClock {
    fn now(&self) -> Timestamp {
        let elapsed = tokio::time::Instant::now().saturating_duration_since(self.origin);
        let by = SignedDuration::try_from(elapsed).unwrap_or(SignedDuration::MAX);
        self.start
            .as_jiff()
            .checked_add(by)
            .map_or(self.start, Timestamp::from_jiff)
    }
}
