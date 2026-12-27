//! `lease::Renewal` and `lease::CompatLock` (plan D0). `CompatLock` needs `WRAPT_TEST_DATABASE_URL`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::time::{Instant, sleep, timeout};
use wrapt_db::lease::{AdvisoryKey, CompatLock, Renewal};
use wrapt_testkit::TestDb;

type Answer = Result<bool, String>;

fn renewing(
    calls: Arc<AtomicUsize>,
    answer: impl Fn(usize) -> Answer + Send + Sync + 'static,
) -> impl Fn() -> Pin<Box<dyn std::future::Future<Output = Answer> + Send>> + Send + Sync + 'static
{
    move || {
        let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
        let a = answer(n);
        Box::pin(async move { a })
    }
}

const MS: fn(u64) -> Duration = Duration::from_millis;

#[tokio::test]
async fn renewal_calls_the_closure_on_schedule() {
    let calls = Arc::new(AtomicUsize::new(0));
    let r = Renewal::start(
        Instant::now(),
        Duration::from_secs(60),
        Duration::from_secs(1),
        MS(50),
        renewing(calls.clone(), |_| Ok(true)),
    );
    sleep(MS(430)).await;
    let n = calls.load(Ordering::SeqCst);
    assert!((5..=9).contains(&n), "{n}");
    assert!(!r.is_lost());
}

#[tokio::test]
async fn lost_resolves_after_not_held() {
    let calls = Arc::new(AtomicUsize::new(0));
    let r = Renewal::start(
        Instant::now(),
        Duration::from_secs(60),
        Duration::from_secs(1),
        MS(30),
        renewing(calls, |n| Ok(n < 3)),
    );
    timeout(Duration::from_secs(2), r.lost()).await.unwrap();
    assert!(r.is_lost());
    // callable again and from a clone
    timeout(MS(100), r.lost()).await.unwrap();
}

#[tokio::test]
async fn lost_resolves_when_the_deadline_passes_while_renewals_fail() {
    let calls = Arc::new(AtomicUsize::new(0));
    let started = Instant::now();
    let r = Renewal::start(
        started,
        MS(600),
        MS(100),
        MS(30),
        renewing(calls.clone(), |_| Err("db down".to_owned())),
    );
    assert_eq!(r.deadline(), started + MS(500));
    sleep(MS(200)).await;
    assert!(!r.is_lost(), "errors alone do not end it early");
    timeout(Duration::from_secs(2), r.lost()).await.unwrap();
    assert!(started.elapsed() >= MS(490));
    assert!(calls.load(Ordering::SeqCst) >= 3);
}

#[tokio::test]
async fn confirmed_renewals_keep_it_alive_past_the_initial_deadline() {
    let calls = Arc::new(AtomicUsize::new(0));
    let started = Instant::now();
    let r = Renewal::start(
        started,
        MS(300),
        MS(100),
        MS(40),
        renewing(calls, |_| Ok(true)),
    );
    let first = r.deadline();
    sleep(MS(700)).await;
    assert!(!r.is_lost());
    assert!(r.deadline() > first + MS(300));
}

#[tokio::test]
async fn dropping_the_renewal_stops_the_calls() {
    let calls = Arc::new(AtomicUsize::new(0));
    let r = Renewal::start(
        Instant::now(),
        Duration::from_secs(60),
        Duration::from_secs(1),
        MS(20),
        renewing(calls.clone(), |_| Ok(true)),
    );
    sleep(MS(150)).await;
    drop(r);
    sleep(MS(50)).await;
    let n = calls.load(Ordering::SeqCst);
    sleep(MS(200)).await;
    assert_eq!(calls.load(Ordering::SeqCst), n);
}

#[tokio::test]
async fn compat_lock_is_exclusive_detached_and_released_on_drop() {
    let test = TestDb::new().await.unwrap();
    let db = test.db();
    let key = AdvisoryKey::Two(0x5157_0001, 42);
    let before = db.pool().size();
    let held = CompatLock::try_acquire(db, key).await.unwrap().unwrap();
    assert!(
        db.pool().size() <= before,
        "the lock connection is detached"
    );
    assert!(
        CompatLock::try_acquire(db, key).await.unwrap().is_none(),
        "refused while held"
    );
    // The one-key form is a different key space and independent.
    let one = CompatLock::try_acquire(db, AdvisoryKey::One(0x5157_0002))
        .await
        .unwrap()
        .unwrap();
    one.release().await;
    held.release().await;
    let again = CompatLock::try_acquire(db, key).await.unwrap().unwrap();
    drop(again);
    // Drop ends the session; Postgres frees the lock shortly after.
    let mut got = None;
    for _ in 0..50 {
        if let Some(l) = CompatLock::try_acquire(db, key).await.unwrap() {
            got = Some(l);
            break;
        }
        sleep(MS(100)).await;
    }
    assert!(got.is_some(), "the lock is gone after drop");
}

#[tokio::test]
async fn compat_lock_check_sees_a_lock_whose_session_was_terminated() {
    let test = TestDb::new().await.unwrap();
    let db = test.db();
    for key in [
        AdvisoryKey::Two(0x5157_0003, -7),
        AdvisoryKey::One(0x5157_0004_0000_0009),
    ] {
        let mut held = CompatLock::try_acquire(db, key).await.unwrap().unwrap();
        assert!(held.check().await.unwrap(), "held: {key:?}");
        // Find the holder's backend from another connection and terminate it.
        let (class, obj, sub): (i64, i64, i16) = match key {
            AdvisoryKey::One(k) => ((k >> 32) & 0xffff_ffff, k & 0xffff_ffff, 1),
            AdvisoryKey::Two(a, b) => (i64::from(a) & 0xffff_ffff, i64::from(b) & 0xffff_ffff, 2),
        };
        let pid: i32 = sqlx::query_scalar(
            "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted
               AND classid = $1::bigint::oid AND objid = $2::bigint::oid AND objsubid = $3",
        )
        .bind(class)
        .bind(obj)
        .bind(sub)
        .fetch_one(test.admin())
        .await
        .unwrap();
        let terminated: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)")
            .bind(pid)
            .fetch_one(test.admin())
            .await
            .unwrap();
        assert!(terminated);
        let mut lost = false;
        for _ in 0..50 {
            if !matches!(held.check().await, Ok(true)) {
                lost = true;
                break;
            }
            sleep(MS(100)).await;
        }
        assert!(lost, "check no longer reports the lock held: {key:?}");
    }
}
