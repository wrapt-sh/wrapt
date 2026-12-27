//! The per-source limiter (DT7a D9; ADR-0074 section 4; ADR-0015 "Sync jobs").
//!
//! One [`Limiter`] per Stripe account, shared by every client of that source in the process
//! (`Arc`), in front of every attempt, retries included. In order, [`Limiter::acquire`]:
//!
//! 1. takes one of 4 in-flight slots, held by the returned [`Permit`] for the request;
//! 2. waits for the in-process smoothing (a `governor` limiter at the budget `B` a second) so
//!    a process does not spend the second's budget in one burst;
//! 3. asks the shared [`CallGate`] on the window key `<gate_key>:s<SS>` (`SS` the UTC second of
//!    the minute) with `per_minute = B`. Sixty rotating buckets, each of capacity `B` that
//!    refills `B` a minute, so all workers together get at most `B` calls in one wall-clock
//!    second and a cold start cannot burst.
//!
//! After a 429 the process's budget halves (`max(1, B/2)`) for 10 minutes. The halved
//! `per_minute` also caps the shared window, because `jobs::rate_limit` caps a bucket at the
//! newest `per_minute` it sees.
//!
//! **One clock.** Windows, cooldown and smoothing all read the injected [`Clock`], and every wait
//! is `tokio::time::sleep`, so paused Tokio time (with the `fake` feature's `TokioClock`) drives
//! all of it. Nothing here reads `Instant` or the wall clock directly.

use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use governor::clock::Clock as GovernorClock;
use governor::middleware::NoOpMiddleware;
use governor::nanos::Nanos;
use governor::state::{InMemoryState, NotKeyed};
use governor::{Quota, RateLimiter};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use wrapt_core::time::{Clock, Timestamp};
use wrapt_integrations_api::sdk::{CallGate, CallOutcome, ConnectorError};

use crate::config::RateProfile;
use crate::error::{Diagnostic, StripeError};

/// Requests in flight per source (ADR-0074 section 4).
pub const MAX_IN_FLIGHT: usize = 4;
/// How long a 429 halves the budget.
pub const COOLDOWN: Duration = Duration::from_secs(10 * 60);

/// The `retry_after` reported when the in-flight slots stay taken for the whole budget.
const MIN_RETRY_AFTER: Duration = Duration::from_secs(1);

const NANOS_PER_SECOND: i128 = 1_000_000_000;

/// governor's view of the injected clock: nanoseconds since the limiter was made.
#[derive(Clone)]
struct ClockAdapter {
    clock: Arc<dyn Clock>,
    base: Timestamp,
}

impl GovernorClock for ClockAdapter {
    type Instant = Nanos;

    fn now(&self) -> Nanos {
        let elapsed = self.clock.now().as_nanosecond() - self.base.as_nanosecond();
        Nanos::from(u64::try_from(elapsed.max(0)).unwrap_or(u64::MAX))
    }
}

type Smoother = RateLimiter<NotKeyed, InMemoryState, ClockAdapter, NoOpMiddleware<Nanos>>;

struct State {
    /// The budget the smoother was built for.
    rate: u32,
    smoother: Arc<Smoother>,
    cooling_until: Option<Timestamp>,
}

/// A held in-flight slot; dropping it frees the slot.
#[derive(Debug)]
pub struct Permit {
    _slot: OwnedSemaphorePermit,
    waited: Duration,
}

impl Permit {
    /// How long acquiring this permit waited (slot, smoothing and gate), on the injected clock.
    #[must_use]
    pub fn waited(&self) -> Duration {
        self.waited
    }
}

/// The shared limiter of one source.
pub struct Limiter {
    gate: Arc<dyn CallGate>,
    clock: Arc<dyn Clock>,
    adapter: ClockAdapter,
    gate_key: String,
    budget: u32,
    max_wait: Duration,
    slots: Arc<Semaphore>,
    state: Mutex<State>,
}

impl std::fmt::Debug for Limiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Limiter")
            .field("gate_key", &self.gate_key)
            .field("budget", &self.budget)
            .field("max_wait", &self.max_wait)
            .finish_non_exhaustive()
    }
}

impl Limiter {
    /// A limiter for the source `gate_key` (`stripe:<source key>`) with the budget of `profile`.
    /// Waits for the gate longer than `max_wait` in total are returned as `RateLimited`.
    #[must_use]
    pub fn new(
        gate: Arc<dyn CallGate>,
        clock: Arc<dyn Clock>,
        gate_key: impl Into<String>,
        profile: RateProfile,
        max_wait: Duration,
    ) -> Self {
        let adapter = ClockAdapter {
            base: clock.now(),
            clock: clock.clone(),
        };
        let budget = profile.per_second();
        let smoother = Arc::new(smoother(budget, &adapter));
        Self {
            gate,
            clock,
            adapter,
            gate_key: gate_key.into(),
            budget,
            max_wait,
            slots: Arc::new(Semaphore::new(MAX_IN_FLIGHT)),
            state: Mutex::new(State {
                rate: budget,
                smoother,
                cooling_until: None,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The budget now and the smoother for it; a change of budget (a cooldown starting or
    /// ending) builds a new smoother.
    fn current(&self) -> (u32, Arc<Smoother>) {
        let now = self.clock.now();
        let mut s = self.lock();
        let cooling = s.cooling_until.is_some_and(|until| now < until);
        if !cooling {
            s.cooling_until = None;
        }
        let rate = if cooling {
            (self.budget / 2).max(1)
        } else {
            self.budget
        };
        if rate != s.rate {
            s.rate = rate;
            s.smoother = Arc::new(smoother(rate, &self.adapter));
        }
        (rate, s.smoother.clone())
    }

    /// Waits for a slot, the smoothing and the gate within the limiter's own `max_wait`; the
    /// permit is held for the request. See [`acquire_within`](Self::acquire_within).
    ///
    /// # Errors
    /// As [`acquire_within`](Self::acquire_within).
    pub async fn acquire(&self) -> Result<Permit, StripeError> {
        self.acquire_within(self.max_wait).await
    }

    /// Waits for a slot, the smoothing and the gate, all together for at most `budget` on the
    /// injected clock (the part of a call's wait budget that is left, DT7a D7). A wait that
    /// would pass the budget is not slept. [`Permit::waited`] says how much was spent.
    ///
    /// # Errors
    /// [`StripeError::RateLimited`] when a wait (the slot, the smoothing or the gate) does not
    /// fit in `budget`; [`StripeError::Gate`] when the breaker is open.
    pub async fn acquire_within(&self, budget: Duration) -> Result<Permit, StripeError> {
        let started = self.clock.now();
        let spent = || elapsed_since(started, self.clock.now());
        let over = |wait: Duration| StripeError::rate_limited(wait, None, Diagnostic::default());
        // The semaphore is never closed.
        let closed = |_| StripeError::invalid_local("limiter_closed");
        let slot = match self.slots.clone().try_acquire_owned() {
            Ok(slot) => slot,
            Err(_) => {
                let left = budget.saturating_sub(spent());
                if left.is_zero() {
                    return Err(over(budget.max(MIN_RETRY_AFTER)));
                }
                match tokio::time::timeout(left, self.slots.clone().acquire_owned()).await {
                    Ok(slot) => slot.map_err(closed)?,
                    Err(_) => return Err(over(budget.max(MIN_RETRY_AFTER))),
                }
            }
        };
        loop {
            let (rate, smoother) = self.current();
            // The smoother's wait is at most one spacing (a few hundred ms).
            while let Err(not_until) = smoother.check() {
                let wait = not_until.wait_time_from(self.adapter.now());
                if spent() + wait > budget {
                    return Err(over(wait));
                }
                tokio::time::sleep(wait).await;
            }
            let now = self.clock.now();
            let key = format!("{}:s{:02}", self.gate_key, second_of_minute(now));
            match self.gate.admit(&key, rate).await {
                Ok(()) => {
                    return Ok(Permit {
                        _slot: slot,
                        waited: spent(),
                    });
                }
                Err(ConnectorError::RateLimited { retry_after }) => {
                    // A new window key (full) begins with the next second.
                    let wait = retry_after.min(until_next_second(now));
                    if spent() + wait > budget {
                        return Err(over(retry_after));
                    }
                    tokio::time::sleep(wait).await;
                }
                Err(other) => return Err(StripeError::Gate(other)),
            }
        }
    }

    /// Reports an attempt's outcome to the gate; a 429 also starts the cooldown.
    pub async fn record(&self, outcome: CallOutcome) {
        if matches!(outcome, CallOutcome::RateLimited { .. }) {
            let until = self
                .clock
                .now()
                .as_jiff()
                .checked_add(jiff::SignedDuration::from_secs(
                    i64::try_from(COOLDOWN.as_secs()).unwrap_or(i64::MAX),
                ))
                .map(Timestamp::from_jiff);
            if let Ok(until) = until {
                self.lock().cooling_until = Some(until);
            }
        }
        self.gate.record(outcome).await;
    }
}

fn smoother(rate: u32, adapter: &ClockAdapter) -> Smoother {
    let rate = NonZeroU32::new(rate.max(1)).unwrap_or(NonZeroU32::MIN);
    // One call every 1/rate seconds with no burst: the calls of a second are spread out.
    let quota = Quota::with_period(Duration::from_secs(1) / rate.get())
        .unwrap_or_else(|| Quota::per_second(rate))
        .allow_burst(NonZeroU32::MIN);
    RateLimiter::direct_with_clock(quota, adapter.clone())
}

fn second_of_minute(now: Timestamp) -> i64 {
    now.as_jiff().as_second().rem_euclid(60)
}

fn until_next_second(now: Timestamp) -> Duration {
    let into = now.as_nanosecond().rem_euclid(NANOS_PER_SECOND);
    let left = u64::try_from(NANOS_PER_SECOND - into).unwrap_or(1_000_000_000);
    Duration::from_nanos(left)
}

fn elapsed_since(start: Timestamp, now: Timestamp) -> Duration {
    let nanos = (now.as_nanosecond() - start.as_nanosecond()).max(0);
    Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
}
