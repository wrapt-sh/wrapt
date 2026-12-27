//! The per-source limiter (DT7a D9) on paused Tokio time: windows, smoothing, in-flight cap,
//! cooldown, gate waits.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::MemGate;
use tokio::time::Instant;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_integrations_api::sdk::{CallGate, CallOutcome, ConnectorError};
use wrapt_integrations_stripe::fake::TokioClock;
use wrapt_integrations_stripe::{Limiter, RateProfile, StripeError};

const KEY: &str = "stripe:acme";

fn at(s: &str) -> Timestamp {
    s.parse().unwrap()
}

struct Rig {
    clock: Arc<TokioClock>,
    gate: Arc<MemGate>,
}

fn rig(start: &str) -> Rig {
    let clock = Arc::new(TokioClock::new(at(start)));
    let gate = MemGate::new(clock.clone());
    Rig { clock, gate }
}

impl Rig {
    fn limiter(&self, profile: RateProfile, max_wait: Duration) -> Arc<Limiter> {
        Arc::new(Limiter::new(
            self.gate.clone() as Arc<dyn CallGate>,
            self.clock.clone() as Arc<dyn Clock>,
            KEY,
            profile,
            max_wait,
        ))
    }
}

const SECOND_BOUNDARY: &str = "2026-10-27T12:00:00.000Z";
const MID_SECOND: &str = "2026-10-27T12:00:00.250Z";

#[tokio::test(start_paused = true)]
async fn at_most_four_requests_are_in_flight() {
    let rig = rig(MID_SECOND);
    let limiter = rig.limiter(RateProfile::Backfill, Duration::from_secs(5));
    let now = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let mut tasks = Vec::new();
    for _ in 0..12 {
        let (limiter, now, peak) = (limiter.clone(), now.clone(), peak.clone());
        tasks.push(tokio::spawn(async move {
            let permit = limiter.acquire().await.unwrap();
            let n = now.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(n, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_secs(2)).await;
            now.fetch_sub(1, Ordering::SeqCst);
            drop(permit);
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    assert_eq!(peak.load(Ordering::SeqCst), 4);
}

#[tokio::test(start_paused = true)]
async fn the_governor_spaces_backfill_calls_at_fifteen_a_second() {
    let rig = rig(SECOND_BOUNDARY);
    let limiter = rig.limiter(RateProfile::Backfill, Duration::from_secs(5));
    let mut times = Vec::new();
    for _ in 0..31 {
        drop(limiter.acquire().await.unwrap());
        times.push(Instant::now());
    }
    for pair in times.windows(2) {
        assert!(pair[1] - pair[0] >= Duration::from_millis(66), "{pair:?}");
    }
    // 31 calls need 30 gaps of 1/15 s: two seconds, not one burst.
    assert!(times[30] - times[0] >= Duration::from_secs(2));
    assert!(rig.gate.admissions().iter().all(|a| a.granted));
}

#[tokio::test(start_paused = true)]
async fn the_governor_spaces_steady_calls_at_five_a_second() {
    let rig = rig(SECOND_BOUNDARY);
    let limiter = rig.limiter(RateProfile::Steady, Duration::from_secs(5));
    let mut times = Vec::new();
    for _ in 0..11 {
        drop(limiter.acquire().await.unwrap());
        times.push(Instant::now());
    }
    for pair in times.windows(2) {
        assert!(pair[1] - pair[0] >= Duration::from_millis(199), "{pair:?}");
    }
    assert!(times[10] - times[0] >= Duration::from_secs(2));
}

#[tokio::test(start_paused = true)]
async fn the_gate_gets_the_window_key_of_the_current_second() {
    let rig = rig("2026-10-27T12:00:07.250Z");
    let backfill = rig.limiter(RateProfile::Backfill, Duration::from_secs(5));
    drop(backfill.acquire().await.unwrap());
    tokio::time::sleep(Duration::from_secs(3)).await;
    drop(backfill.acquire().await.unwrap());
    let steady = rig.limiter(RateProfile::Steady, Duration::from_secs(5));
    drop(steady.acquire().await.unwrap());
    let seen: Vec<(String, u32)> = rig
        .gate
        .admissions()
        .into_iter()
        .map(|a| (a.key, a.per_minute))
        .collect();
    assert_eq!(
        seen,
        vec![
            ("stripe:acme:s07".to_owned(), 15),
            ("stripe:acme:s10".to_owned(), 15),
            ("stripe:acme:s10".to_owned(), 5),
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn the_second_of_the_minute_is_zero_padded_and_wraps() {
    let rig = rig("2026-10-27T12:00:59.900Z");
    let limiter = rig.limiter(RateProfile::Backfill, Duration::from_secs(5));
    drop(limiter.acquire().await.unwrap());
    tokio::time::sleep(Duration::from_millis(200)).await;
    drop(limiter.acquire().await.unwrap());
    let keys: Vec<String> = rig.gate.admissions().into_iter().map(|a| a.key).collect();
    assert_eq!(keys, vec!["stripe:acme:s59", "stripe:acme:s00"]);
}

/// Granted admissions per whole wall-clock second.
fn per_second(gate: &MemGate) -> BTreeMap<i64, usize> {
    let mut m = BTreeMap::new();
    for a in gate.granted() {
        *m.entry(a.at.as_jiff().as_second()).or_insert(0) += 1;
    }
    m
}

#[tokio::test(start_paused = true)]
async fn two_limiters_share_one_budget_per_second() {
    let rig = rig(MID_SECOND);
    let a = rig.limiter(RateProfile::Backfill, Duration::from_secs(5));
    let b = rig.limiter(RateProfile::Backfill, Duration::from_secs(5));
    let done = Arc::new(AtomicUsize::new(0));
    let mut tasks = Vec::new();
    for limiter in [a, b] {
        for _ in 0..4 {
            let (limiter, done) = (limiter.clone(), done.clone());
            tasks.push(tokio::spawn(async move {
                for _ in 0..12 {
                    drop(limiter.acquire().await.unwrap());
                    done.fetch_add(1, Ordering::SeqCst);
                }
            }));
        }
    }
    for t in tasks {
        t.await.unwrap();
    }
    assert_eq!(done.load(Ordering::SeqCst), 96);
    assert_eq!(rig.gate.granted().len(), 96);
    let counts = per_second(&rig.gate);
    assert!(
        counts.values().all(|&n| n <= 15),
        "more than the budget in one second: {counts:?}"
    );
    // The gate really held calls back: the two limiters alone would have sent 30 a second.
    assert!(rig.gate.admissions().iter().any(|a| !a.granted));
}

#[tokio::test(start_paused = true)]
async fn a_cold_start_does_not_burst() {
    let rig = rig(SECOND_BOUNDARY);
    let a = rig.limiter(RateProfile::Backfill, Duration::from_secs(60));
    let b = rig.limiter(RateProfile::Backfill, Duration::from_secs(60));
    let start = Instant::now();
    let mut tasks = Vec::new();
    for limiter in [a, b] {
        for _ in 0..50 {
            let limiter = limiter.clone();
            tasks.push(tokio::spawn(async move {
                drop(limiter.acquire().await.unwrap());
                Instant::now()
            }));
        }
    }
    let mut finished = Vec::new();
    for t in tasks {
        finished.push(t.await.unwrap());
    }
    // 100 calls cannot all go in the first second (a per-minute bucket would let them).
    let first_second = finished
        .iter()
        .filter(|t| **t - start < Duration::from_secs(1))
        .count();
    assert!(
        first_second <= 15,
        "{first_second} calls in the first second"
    );
    let counts = per_second(&rig.gate);
    assert!(counts.values().all(|&n| n <= 15), "{counts:?}");
}

#[tokio::test(start_paused = true)]
async fn a_429_halves_the_budget_for_exactly_ten_minutes() {
    let rig = rig(SECOND_BOUNDARY);
    let limiter = rig.limiter(RateProfile::Backfill, Duration::from_secs(5));
    drop(limiter.acquire().await.unwrap());
    limiter
        .record(CallOutcome::RateLimited {
            retry_after: Duration::from_secs(1),
        })
        .await;
    let before = Instant::now();
    drop(limiter.acquire().await.unwrap());
    drop(limiter.acquire().await.unwrap());
    // Halved: 7 a second, so two calls are at least 1/7 s apart.
    assert!(Instant::now() - before >= Duration::from_millis(142));
    tokio::time::sleep(Duration::from_secs(10 * 60 - 1) - (Instant::now() - before)).await;
    drop(limiter.acquire().await.unwrap());
    tokio::time::sleep(Duration::from_secs(1)).await;
    drop(limiter.acquire().await.unwrap());
    let per_minute: Vec<u32> = rig.gate.admissions().iter().map(|a| a.per_minute).collect();
    assert_eq!(per_minute.first(), Some(&15));
    assert_eq!(per_minute[1], 7);
    assert_eq!(per_minute[2], 7);
    // 9:59 after the 429 -> still cooling; 10:00 after it -> back to 15.
    assert_eq!(per_minute[per_minute.len() - 2], 7);
    assert_eq!(per_minute[per_minute.len() - 1], 15);
}

#[tokio::test(start_paused = true)]
async fn a_cooling_limiter_caps_the_shared_window_for_the_other() {
    let rig = rig(SECOND_BOUNDARY);
    let healthy = rig.limiter(RateProfile::Backfill, Duration::from_secs(5));
    let cooling = rig.limiter(RateProfile::Backfill, Duration::from_secs(5));
    cooling
        .record(CallOutcome::RateLimited {
            retry_after: Duration::from_secs(1),
        })
        .await;
    drop(healthy.acquire().await.unwrap());
    assert!((rig.gate.tokens("stripe:acme:s00").unwrap() - 14.0).abs() < 0.01);
    drop(cooling.acquire().await.unwrap());
    // 15 -> 14 (healthy) -> capped at 7 by the cooling limiter's `per_minute` -> 6.
    assert!(rig.gate.tokens("stripe:acme:s00").unwrap() <= 6.01);
    // The healthy limiter now finds the window capped for everyone.
    drop(healthy.acquire().await.unwrap());
    assert!(rig.gate.tokens("stripe:acme:s00").unwrap() <= 6.01);
}

#[tokio::test(start_paused = true)]
async fn a_gate_wait_within_max_wait_is_slept_and_retried() {
    let rig = rig(MID_SECOND);
    let limiter = rig.limiter(RateProfile::Backfill, Duration::from_secs(5));
    for _ in 0..2 {
        rig.gate.force(Err(ConnectorError::RateLimited {
            retry_after: Duration::from_millis(200),
        }));
    }
    let start = Instant::now();
    drop(limiter.acquire().await.unwrap());
    assert_eq!(Instant::now() - start, Duration::from_millis(400));
    assert_eq!(rig.gate.admissions().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_gate_wait_is_capped_at_the_next_second() {
    let rig = rig(MID_SECOND);
    let limiter = rig.limiter(RateProfile::Backfill, Duration::from_secs(5));
    rig.gate.force(Err(ConnectorError::RateLimited {
        retry_after: Duration::from_secs(30),
    }));
    let start = Instant::now();
    drop(limiter.acquire().await.unwrap());
    // 12:00:00.250 -> the next second begins in 750 ms; the new window key is full.
    assert_eq!(Instant::now() - start, Duration::from_millis(750));
    let keys: Vec<String> = rig.gate.admissions().into_iter().map(|a| a.key).collect();
    assert_eq!(keys, vec!["stripe:acme:s00", "stripe:acme:s01"]);
}

#[tokio::test(start_paused = true)]
async fn a_gate_wait_beyond_max_wait_returns_at_once() {
    let rig = rig(MID_SECOND);
    let limiter = rig.limiter(RateProfile::Backfill, Duration::from_millis(100));
    rig.gate.force(Err(ConnectorError::RateLimited {
        retry_after: Duration::from_secs(5),
    }));
    let start = Instant::now();
    let error = limiter.acquire().await.expect_err("rate limited");
    assert_eq!(Instant::now() - start, Duration::ZERO);
    assert!(
        matches!(error, StripeError::RateLimited { retry_after, .. } if retry_after == Duration::from_secs(5)),
        "{error:?}"
    );
    assert_eq!(rig.gate.admissions().len(), 1);
    // The permit went back: the limiter still works.
    drop(limiter.acquire().await.unwrap());
}

#[tokio::test(start_paused = true)]
async fn gate_waits_add_up_to_max_wait() {
    let rig = rig(SECOND_BOUNDARY);
    let limiter = rig.limiter(RateProfile::Backfill, Duration::from_secs(1));
    rig.gate.always(ConnectorError::RateLimited {
        retry_after: Duration::from_millis(200),
    });
    let start = Instant::now();
    let error = limiter.acquire().await.expect_err("rate limited");
    assert!(
        matches!(error, StripeError::RateLimited { .. }),
        "{error:?}"
    );
    assert_eq!(Instant::now() - start, Duration::from_secs(1));
    assert_eq!(rig.gate.admissions().len(), 6);
}

#[tokio::test(start_paused = true)]
async fn an_open_breaker_is_a_gate_error_and_frees_the_slot() {
    let rig = rig(MID_SECOND);
    let limiter = rig.limiter(RateProfile::Backfill, Duration::from_secs(5));
    let until = at("2026-10-27T12:05:00Z");
    rig.gate.always(ConnectorError::Unavailable { until });
    for _ in 0..6 {
        let error = limiter.acquire().await.expect_err("unavailable");
        assert_eq!(
            error,
            StripeError::Gate(ConnectorError::Unavailable { until })
        );
    }
}

#[tokio::test(start_paused = true)]
async fn outcomes_reach_the_gate_in_order() {
    let rig = rig(MID_SECOND);
    let limiter = rig.limiter(RateProfile::Backfill, Duration::from_secs(5));
    let limited = CallOutcome::RateLimited {
        retry_after: Duration::from_secs(3),
    };
    limiter.record(CallOutcome::Ok).await;
    limiter.record(CallOutcome::Failure).await;
    limiter.record(limited).await;
    assert_eq!(
        rig.gate.outcomes(),
        vec![CallOutcome::Ok, CallOutcome::Failure, limited]
    );
}

#[tokio::test(start_paused = true)]
async fn only_a_429_starts_the_cooldown() {
    let rig = rig(SECOND_BOUNDARY);
    let limiter = rig.limiter(RateProfile::Backfill, Duration::from_secs(5));
    limiter.record(CallOutcome::Ok).await;
    limiter.record(CallOutcome::Failure).await;
    drop(limiter.acquire().await.unwrap());
    assert_eq!(rig.gate.admissions()[0].per_minute, 15);
}

// ---------------------------------------------------------------------------------------------
// One wait budget per call

#[tokio::test(start_paused = true)]
async fn waiting_for_an_in_flight_slot_counts_against_max_wait() {
    let rig = rig(SECOND_BOUNDARY);
    let limiter = rig.limiter(RateProfile::Backfill, Duration::from_secs(2));
    let mut held = Vec::new();
    for _ in 0..4 {
        held.push(limiter.acquire().await.unwrap());
    }
    let started = Instant::now();
    let result = tokio::time::timeout(Duration::from_secs(30), limiter.acquire())
        .await
        .expect("a call that waits for a slot must stop at max_wait, not wait for ever");
    assert!(
        matches!(result, Err(StripeError::RateLimited { .. })),
        "{result:?}"
    );
    assert_eq!(started.elapsed(), Duration::from_secs(2));
    drop(held);
}

#[tokio::test(start_paused = true)]
async fn smoothing_and_gate_waits_share_one_budget() {
    let rig = rig(SECOND_BOUNDARY);
    let limiter = rig.limiter(RateProfile::Backfill, Duration::from_millis(650));
    drop(limiter.acquire().await.unwrap());
    // The second call waits about 66 ms for the smoother, then the gate holds it back 600 ms:
    // 666 ms does not fit in 650 ms, though each wait alone does.
    rig.gate.force(Err(ConnectorError::RateLimited {
        retry_after: Duration::from_millis(600),
    }));
    let result = limiter.acquire().await;
    assert!(
        matches!(result, Err(StripeError::RateLimited { .. })),
        "{result:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_smoothing_wait_beyond_the_budget_is_not_slept() {
    let rig = rig(SECOND_BOUNDARY);
    let limiter = rig.limiter(RateProfile::Steady, Duration::from_millis(50));
    drop(limiter.acquire().await.unwrap());
    let started = Instant::now();
    // The next slot of the 5 a second smoother is 200 ms away.
    let result = limiter.acquire().await;
    assert!(
        matches!(&result, Err(StripeError::RateLimited { retry_after, .. }) if *retry_after > Duration::from_millis(50)),
        "{result:?}"
    );
    assert!(started.elapsed() < Duration::from_millis(50));
}
#[tokio::test(start_paused = true)]
async fn acquire_within_reports_what_it_waited() {
    let rig = rig(SECOND_BOUNDARY);
    let limiter = rig.limiter(RateProfile::Steady, Duration::from_secs(5));
    drop(limiter.acquire().await.unwrap());
    let permit = limiter
        .acquire_within(Duration::from_secs(1))
        .await
        .unwrap();
    assert!(permit.waited() >= Duration::from_millis(199));
    assert!(permit.waited() <= Duration::from_millis(250));
}
