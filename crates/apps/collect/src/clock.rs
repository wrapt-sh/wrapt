//! The edge's clock: wall time that follows tokio's clock, so a test that pauses and advances
//! tokio time moves the batcher's timers, the manifests' minutes and the retry deadlines
//! together.

use jiff::Timestamp;
use tokio::time::Instant;
use wrapt_core::time::{Clock as _, SystemClock};

/// A wall clock anchored at a start time and advanced by tokio's monotonic clock.
#[derive(Debug, Clone, Copy)]
pub struct Clock {
    base: Timestamp,
    started: Instant,
}

impl Clock {
    /// A clock that starts at the system time now.
    #[must_use]
    pub fn system() -> Self {
        Self::starting_at(SystemClock.now().as_jiff())
    }

    /// A clock that reads `start` now (tests pick a start just before a minute or hour boundary).
    #[must_use]
    pub fn starting_at(start: Timestamp) -> Self {
        Self {
            base: start,
            started: Instant::now(),
        }
    }

    /// The current time.
    #[must_use]
    pub fn now(&self) -> Timestamp {
        let elapsed = Instant::now().saturating_duration_since(self.started);
        self.base.checked_add(elapsed).unwrap_or(self.base)
    }
}

/// `at` rounded down to the minute.
#[must_use]
pub fn floor_minute(at: Timestamp) -> Timestamp {
    let ms = at.as_millisecond();
    Timestamp::from_millisecond(ms - ms.rem_euclid(60_000)).unwrap_or(at)
}
