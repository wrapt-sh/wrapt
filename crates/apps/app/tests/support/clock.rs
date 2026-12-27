//! A manual clock that keeps moving while something is awaited.

use std::future::Future;
use std::time::Duration;

use tokio::time::Instant;
use wrapt_core::time::ManualClock;

/// Awaits `work` while `clock` moves with real time. The Stripe limiter sleeps for real and then
/// reads the clock again: with a clock that stands still it would sleep for ever.
pub async fn running<F: Future>(clock: &ManualClock, work: F) -> F::Output {
    let mut work = std::pin::pin!(work);
    let mut tick = tokio::time::interval(Duration::from_millis(5));
    let mut last = Instant::now();
    loop {
        tokio::select! {
            out = &mut work => return out,
            _ = tick.tick() => {
                let now = Instant::now();
                clock.advance(jiff::SignedDuration::try_from(now - last).unwrap());
                last = now;
            }
        }
    }
}
