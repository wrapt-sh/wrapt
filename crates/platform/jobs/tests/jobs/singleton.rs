//! Singleton leases (plan D11, T10).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use sqlx::{Connection, query};
use tokio::sync::oneshot;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, ManualClock, SystemClock};
use wrapt_jobs::{LeaderToken, SingletonConfig, Singletons};
use wrapt_testkit::{TestDb, manual_clock};

const TTL: Duration = Duration::from_millis(400);
const BEAT: Duration = Duration::from_millis(100);
const POLL: Duration = Duration::from_millis(40);
/// Tests on the real clock that never need a lease to run out use a long lease, so a slow
/// machine cannot make a leader fence itself.
const LONG_TTL: Duration = Duration::from_secs(120);
/// A heartbeat that never fires within a test, for manual-clock tests that move time by hand.
const NO_BEAT: Duration = Duration::from_secs(600);

fn config(holder: &str, ttl: Duration, heartbeat: Duration) -> SingletonConfig {
    SingletonConfig {
        holder: holder.to_owned(),
        ttl,
        heartbeat,
        poll: POLL,
    }
}

fn singletons_with(
    test: &TestDb,
    clock: &Arc<dyn Clock>,
    holder: &str,
    ttl: Duration,
    heartbeat: Duration,
) -> Singletons {
    Singletons::new(
        support::db(test),
        Ctx::system("singleton-test", Arc::clone(clock)),
        Arc::clone(clock),
        config(holder, ttl, heartbeat),
    )
}

/// Real-time heartbeats on a long lease.
fn singletons(test: &TestDb, clock: &Arc<dyn Clock>, holder: &str) -> Singletons {
    singletons_with(test, clock, holder, LONG_TTL, BEAT)
}

/// The test's own manual clock moves the lease; no heartbeat interferes.
fn quiet(test: &TestDb, clock: &Arc<dyn Clock>, holder: &str) -> Singletons {
    singletons_with(test, clock, holder, TTL, NO_BEAT)
}

fn real() -> Arc<dyn Clock> {
    Arc::new(SystemClock)
}

fn manual() -> (Arc<ManualClock>, Arc<dyn Clock>) {
    let m = manual_clock();
    let d: Arc<dyn Clock> = m.clone();
    (m, d)
}

async fn eventually(secs: u64, mut cond: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(secs);
    while !cond() {
        assert!(Instant::now() < end, "condition not reached in time");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[test]
fn the_default_config_is_the_documented_one() {
    let c = SingletonConfig::new("me");
    assert_eq!(c.holder, "me");
    assert_eq!(c.ttl, Duration::from_secs(4));
    assert_eq!(c.heartbeat, Duration::from_secs(1));
    assert_eq!(c.poll, Duration::from_secs(1));
}

#[tokio::test]
async fn the_first_acquire_gets_epoch_one_and_a_second_holder_waits() {
    let test = TestDb::new().await.unwrap();
    let (_m, clock) = manual();
    let a = quiet(&test, &clock, "a");
    let b = quiet(&test, &clock, "b");
    let leader = a.try_acquire("fx.one").await.unwrap().unwrap();
    assert_eq!(leader.epoch(), 1);
    assert!(b.try_acquire("fx.one").await.unwrap().is_none());
    // Other names are independent.
    assert_eq!(b.try_acquire("fx.two").await.unwrap().unwrap().epoch(), 1);
    assert!(!leader.lost().is_cancelled());
    assert!(!leader.stopping().is_cancelled());
}

#[tokio::test]
async fn list_shows_holder_epoch_and_lease() {
    let test = TestDb::new().await.unwrap();
    let (_m, clock) = manual();
    let a = quiet(&test, &clock, "holder-a");
    assert!(a.list().await.unwrap().is_empty());
    let leader = a.try_acquire("fx.one").await.unwrap().unwrap();
    let rows = a.list().await.unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.name, "fx.one");
    assert_eq!(row.holder, "holder-a");
    assert_eq!(row.epoch, 1);
    assert_eq!(row.acquired_at, clock.now());
    assert_eq!(
        row.lease_until.as_jiff(),
        clock.now().as_jiff() + jiff::SignedDuration::try_from(TTL).unwrap()
    );
    drop(leader);
}

#[tokio::test]
async fn a_standby_takes_over_after_the_lease_expired_and_the_old_leader_is_fenced() {
    let test = TestDb::new().await.unwrap();
    let (m, clock) = manual();
    let a = quiet(&test, &clock, "a");
    let b = quiet(&test, &clock, "b");
    let first = a.try_acquire("fx.one").await.unwrap().unwrap();
    assert!(b.try_acquire("fx.one").await.unwrap().is_none());
    // The lease ends at exactly now + ttl: still held at that instant.
    m.advance(jiff::SignedDuration::try_from(TTL).unwrap());
    // (The old leader fences itself ttl/3 earlier, as the clock passes that point.)
    m.advance(jiff::SignedDuration::from_secs(1));
    let second = b.try_acquire("fx.one").await.unwrap().unwrap();
    assert_eq!(second.epoch(), 2);
    eventually(30, || first.lost().is_cancelled()).await;
    assert!(!first.stopping().is_cancelled());
    assert!(!second.lost().is_cancelled());
    let rows = a.list().await.unwrap();
    assert_eq!((rows[0].holder.as_str(), rows[0].epoch), ("b", 2));
}

#[tokio::test]
async fn a_lease_is_still_held_at_the_instant_it_ends() {
    let test = TestDb::new().await.unwrap();
    let (m, clock) = manual();
    let a = quiet(&test, &clock, "a");
    let b = quiet(&test, &clock, "b");
    let _first = a.try_acquire("fx.one").await.unwrap().unwrap();
    m.advance(jiff::SignedDuration::try_from(TTL).unwrap());
    assert!(b.try_acquire("fx.one").await.unwrap().is_none());
    m.advance(jiff::SignedDuration::from_micros(1));
    assert!(b.try_acquire("fx.one").await.unwrap().is_some());
}

#[tokio::test]
async fn a_leader_whose_row_was_taken_notices_at_its_next_heartbeat() {
    let test = TestDb::new().await.unwrap();
    // The manual clock never moves, so only a heartbeat can find out.
    let (_m, clock) = manual();
    let a = singletons_with(&test, &clock, "a", TTL, BEAT);
    let leader = a.try_acquire("fx.one").await.unwrap().unwrap();
    query("UPDATE jobs.singleton SET holder = 'thief', epoch = epoch + 1 WHERE name = 'fx.one'")
        .execute(test.admin())
        .await
        .unwrap();
    eventually(30, || leader.lost().is_cancelled()).await;
    assert!(!leader.stopping().is_cancelled());
}

#[tokio::test]
async fn heartbeats_keep_the_lease_alive() {
    let test = TestDb::new().await.unwrap();
    let (m, clock) = manual();
    let a = singletons_with(&test, &clock, "a", TTL, BEAT);
    let b = singletons_with(&test, &clock, "b", TTL, BEAT);
    let leader = a.try_acquire("fx.one").await.unwrap().unwrap();
    // Six leases long, in quarter-lease steps: after each step the leader's heartbeat extends
    // the lease from the new time, so the standby never gets in and the leader never fences itself.
    for _ in 0..6 {
        m.advance(jiff::SignedDuration::try_from(TTL / 4).unwrap());
        let want = clock.now().as_jiff() + jiff::SignedDuration::try_from(TTL).unwrap();
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let rows = a.list().await.unwrap();
            if rows[0].lease_until.as_jiff() >= want {
                break;
            }
            assert!(Instant::now() < end, "no heartbeat landed");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(b.try_acquire("fx.one").await.unwrap().is_none());
        assert!(!leader.lost().is_cancelled());
    }
}

#[tokio::test]
async fn a_leader_whose_heartbeats_cannot_land_stops_before_its_lease_ends() {
    let test = TestDb::new().await.unwrap();
    let (m, clock) = manual();
    let a = singletons_with(&test, &clock, "a", TTL, BEAT);
    let leader = a.try_acquire("fx.one").await.unwrap().unwrap();
    // Heartbeats block on the row lock: nothing can extend the lease.
    let mut conn = test.connect_admin().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    query("SELECT 1 FROM jobs.singleton WHERE name = 'fx.one' FOR UPDATE")
        .execute(&mut *tx)
        .await
        .unwrap();
    tokio::time::sleep(BEAT * 2).await;
    assert!(!leader.lost().is_cancelled());
    // Just before lease_until - ttl/3.
    m.advance(jiff::SignedDuration::try_from(TTL / 2).unwrap());
    tokio::time::sleep(BEAT * 2).await;
    assert!(!leader.lost().is_cancelled());
    // Past it, but the lease itself has not ended yet (ttl is 400 ms).
    m.advance(jiff::SignedDuration::try_from(TTL / 3).unwrap());
    eventually(30, || leader.lost().is_cancelled()).await;
    tx.rollback().await.unwrap();
}

/// Whether the (only) lease is unexpired by the test's clock. (The database container's clock
/// is not the host's, so the database's `now()` is not used.)
async fn holds(s: &Singletons, clock: &Arc<dyn Clock>) -> bool {
    s.list().await.unwrap()[0].lease_until > clock.now()
}

#[tokio::test]
async fn run_works_as_leader_and_stops_gracefully_before_releasing() {
    let test = TestDb::new().await.unwrap();
    let clock = real();
    let a = singletons(&test, &clock, "a");
    let a2 = a.clone();
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let started = Arc::new(AtomicBool::new(false));
    let seen_stop = Arc::new(AtomicBool::new(false));
    let drained = Arc::new(AtomicBool::new(false));
    // The work drains only when the test says so, so the assertions below do not race a timer.
    let drain = Arc::new(tokio::sync::Notify::new());
    let (s2, d2, n2, w2) = (
        started.clone(),
        drained.clone(),
        seen_stop.clone(),
        drain.clone(),
    );
    let run = tokio::spawn(async move {
        a.run(
            "fx.one",
            async move {
                let _ = stop_rx.await;
            },
            move |leader: LeaderToken| {
                let (s, d, n, w) = (s2.clone(), d2.clone(), n2.clone(), w2.clone());
                async move {
                    s.store(true, Ordering::SeqCst);
                    leader.stopping().cancelled().await;
                    n.store(true, Ordering::SeqCst);
                    w.notified().await;
                    d.store(true, Ordering::SeqCst);
                }
            },
        )
        .await
    });
    eventually(30, || started.load(Ordering::SeqCst)).await;
    stop_tx.send(()).unwrap();
    // While the work drains, the lease is still held (not released early).
    eventually(30, || seen_stop.load(Ordering::SeqCst)).await;
    assert!(!drained.load(Ordering::SeqCst));
    let held = holds(&a2, &clock).await;
    assert!(held);
    drain.notify_one();
    run.await.unwrap().unwrap();
    assert!(drained.load(Ordering::SeqCst));
    // Released after the work returned.
    let held = holds(&a2, &clock).await;
    assert!(!held);
}

#[tokio::test]
async fn a_released_lease_is_taken_over_at_the_standbys_next_poll() {
    let test = TestDb::new().await.unwrap();
    let clock = real();
    let a = singletons(&test, &clock, "a");
    let b = singletons(&test, &clock, "b");
    let (stop_a, rx_a) = oneshot::channel::<()>();
    let (stop_b, rx_b) = oneshot::channel::<()>();
    let a_started = Arc::new(AtomicBool::new(false));
    let b_started = Arc::new(AtomicBool::new(false));
    let (a2, b2) = (a_started.clone(), b_started.clone());
    let run_a = tokio::spawn(async move {
        a.run(
            "fx.one",
            async move {
                let _ = rx_a.await;
            },
            move |leader: LeaderToken| {
                let s = a2.clone();
                async move {
                    s.store(true, Ordering::SeqCst);
                    leader.stopping().cancelled().await;
                }
            },
        )
        .await
    });
    eventually(30, || a_started.load(Ordering::SeqCst)).await;
    let run_b = tokio::spawn(async move {
        b.run(
            "fx.one",
            async move {
                let _ = rx_b.await;
            },
            move |leader: LeaderToken| {
                let s = b2.clone();
                async move {
                    s.store(true, Ordering::SeqCst);
                    leader.stopping().cancelled().await;
                }
            },
        )
        .await
    });
    tokio::time::sleep(POLL * 4).await;
    assert!(!b_started.load(Ordering::SeqCst));
    let t = Instant::now();
    stop_a.send(()).unwrap();
    eventually(30, || b_started.load(Ordering::SeqCst)).await;
    // Well inside the lease (ttl 5 s): released, not expired.
    assert!(t.elapsed() < LONG_TTL, "{:?}", t.elapsed());
    run_a.await.unwrap().unwrap();
    let rows = test_rows(&test).await;
    assert_eq!(rows, vec![("b".to_owned(), 2)]);
    stop_b.send(()).unwrap();
    run_b.await.unwrap().unwrap();
}

async fn test_rows(test: &TestDb) -> Vec<(String, i64)> {
    sqlx::query_as("SELECT holder, epoch FROM jobs.singleton ORDER BY name")
        .fetch_all(test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_work_is_dropped_when_the_lease_is_lost() {
    let test = TestDb::new().await.unwrap();
    let clock = real();
    let a = singletons(&test, &clock, "a");
    struct Flag(Arc<AtomicUsize>);
    impl Drop for Flag {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let dropped = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(AtomicUsize::new(0));
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let (d2, s2) = (dropped.clone(), started.clone());
    let run = tokio::spawn(async move {
        a.run(
            "fx.one",
            async move {
                let _ = stop_rx.await;
            },
            move |_leader: LeaderToken| {
                let (d, s) = (d2.clone(), s2.clone());
                async move {
                    s.fetch_add(1, Ordering::SeqCst);
                    let _flag = Flag(d);
                    std::future::pending::<()>().await;
                }
            },
        )
        .await
    });
    eventually(30, || started.load(Ordering::SeqCst) == 1).await;
    query("UPDATE jobs.singleton SET holder = 'thief', epoch = epoch + 1, lease_until = lease_until + interval '1 hour'")
        .execute(test.admin())
        .await
        .unwrap();
    // The work future is dropped at once, not waited for.
    eventually(30, || dropped.load(Ordering::SeqCst) == 1).await;
    // The runner keeps competing but the thief holds the lease: no second start.
    tokio::time::sleep(POLL * 5).await;
    assert_eq!(started.load(Ordering::SeqCst), 1);
    stop_tx.send(()).unwrap();
    run.await.unwrap().unwrap();
    // The thief's row is untouched by the loser's release.
    assert_eq!(test_rows(&test).await, vec![("thief".to_owned(), 2)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn at_most_one_leader_runs_work_at_a_time_across_handovers() {
    let test = TestDb::new().await.unwrap();
    let clock = real();
    let in_flight = Arc::new(AtomicI64::new(0));
    let max = Arc::new(AtomicI64::new(0));
    let runs = Arc::new(AtomicUsize::new(0));
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let mut handles = Vec::new();
    for i in 0..3 {
        let s = singletons(&test, &clock, &format!("h{i}"));
        let (inf, mx, rn) = (in_flight.clone(), max.clone(), runs.clone());
        let mut rx = stop_rx.clone();
        handles.push(tokio::spawn(async move {
            s.run(
                "fx.one",
                async move {
                    let _ = rx.wait_for(|stop| *stop).await;
                },
                move |leader: LeaderToken| {
                    let (inf, mx, rn) = (inf.clone(), mx.clone(), rn.clone());
                    async move {
                        let now = inf.fetch_add(1, Ordering::SeqCst) + 1;
                        mx.fetch_max(now, Ordering::SeqCst);
                        rn.fetch_add(1, Ordering::SeqCst);
                        // Short work, so the lease changes hands many times.
                        tokio::select! {
                            () = tokio::time::sleep(Duration::from_millis(80)) => {}
                            () = leader.stopping().cancelled() => {}
                        }
                        inf.fetch_sub(1, Ordering::SeqCst);
                    }
                },
            )
            .await
        }));
    }
    // Until the lease has changed hands several times (never mind how long that takes).
    eventually(30, || runs.load(Ordering::SeqCst) >= 5).await;
    stop_tx.send(true).unwrap();
    for h in handles {
        h.await.unwrap().unwrap();
    }
    assert_eq!(max.load(Ordering::SeqCst), 1);
    assert!(
        runs.load(Ordering::SeqCst) >= 5,
        "{}",
        runs.load(Ordering::SeqCst)
    );
    assert_eq!(in_flight.load(Ordering::SeqCst), 0);
    // Every handover advanced the epoch.
    let rows = test_rows(&test).await;
    assert!(rows[0].1 >= 5, "{rows:?}");
}

// ---- one heartbeat and one acquire round per process (performance audit F9) ----

/// `(name, lease_until in microseconds since the epoch)` of every row, by name.
async fn lease_micros(test: &TestDb) -> Vec<(String, i64)> {
    sqlx::query_as(
        "SELECT name, (extract(epoch FROM lease_until) * 1000000)::bigint \
         FROM jobs.singleton ORDER BY name",
    )
    .fetch_all(test.admin())
    .await
    .unwrap()
}

async fn heartbeat_micros(test: &TestDb) -> Vec<(String, i64)> {
    sqlx::query_as(
        "SELECT name, (extract(epoch FROM heartbeat_at) * 1000000)::bigint \
         FROM jobs.singleton ORDER BY name",
    )
    .fetch_all(test.admin())
    .await
    .unwrap()
}

fn micros_of(rows: &[(String, i64)], name: &str) -> i64 {
    rows.iter().find(|(n, _)| n == name).unwrap().1
}

/// How many captured statements are heartbeat `UPDATE`s of `jobs.singleton`.
fn heartbeats(statements: &[String]) -> usize {
    statements
        .iter()
        .filter(|s| s.trim_start().starts_with("UPDATE jobs.singleton"))
        .count()
}

/// How many captured statements are acquire `INSERT`s into `jobs.singleton`.
fn acquires(statements: &[String]) -> usize {
    statements
        .iter()
        .filter(|s| s.contains("INSERT INTO jobs.singleton"))
        .count()
}

#[tokio::test]
async fn one_heartbeat_statement_extends_every_lease_of_the_process() {
    let test = TestDb::new().await.unwrap();
    let clock = real();
    let a = singletons_with(&test, &clock, "a", LONG_TTL, BEAT);
    let mut tokens = Vec::new();
    for i in 0..5 {
        tokens.push(a.try_acquire(&format!("fx.{i}")).await.unwrap().unwrap());
    }
    let before = heartbeat_micros(&test).await;
    let window = Duration::from_millis(550);
    let capture = wrapt_testkit::statements::capture();
    tokio::time::sleep(window).await;
    let statements = capture.finish();
    // A beat never fires more often than its period, so a slow machine only lowers the count.
    let most = (window.as_millis() / BEAT.as_millis()) as usize + 2;
    let count = heartbeats(&statements);
    assert!(
        count <= most,
        "{count} heartbeat statements: {statements:?}"
    );
    let after = heartbeat_micros(&test).await;
    for ((name, was), (_, now)) in before.iter().zip(&after) {
        assert!(now > was, "{name}: heartbeat_at did not advance");
    }
    drop(tokens);
}

#[tokio::test]
async fn a_standby_tries_every_name_with_one_statement_per_poll() {
    let test = TestDb::new().await.unwrap();
    let clock = real();
    let a = singletons(&test, &clock, "a");
    let b = singletons_with(&test, &clock, "b", LONG_TTL, BEAT);
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let started = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    let names: Vec<String> = (0..5).map(|i| format!("fx.{i}")).collect();
    for (who, singletons) in [(true, &a), (false, &b)] {
        if !who {
            eventually(30, || started.load(Ordering::SeqCst) == 5).await;
        }
        for name in &names {
            let s = singletons.clone();
            let name = name.clone();
            let mut rx = stop_rx.clone();
            let started = started.clone();
            handles.push(tokio::spawn(async move {
                s.run(
                    &name,
                    async move {
                        let _ = rx.wait_for(|stop| *stop).await;
                    },
                    move |leader: LeaderToken| {
                        let started = started.clone();
                        async move {
                            started.fetch_add(1, Ordering::SeqCst);
                            leader.stopping().cancelled().await;
                        }
                    },
                )
                .await
            }));
        }
    }
    // B's first attempts are over.
    tokio::time::sleep(POLL * 5).await;
    let before = test_rows(&test).await;
    let window = Duration::from_millis(400);
    let capture = wrapt_testkit::statements::capture();
    tokio::time::sleep(window).await;
    let statements = capture.finish();
    let most = (window.as_millis() / POLL.as_millis()) as usize + 2;
    let count = acquires(&statements);
    assert!(count <= most, "{count} acquire statements: {statements:?}");
    assert_eq!(test_rows(&test).await, before, "nothing was taken over");
    assert_eq!(started.load(Ordering::SeqCst), 5);
    stop_tx.send(true).unwrap();
    for h in handles {
        h.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn a_standby_poll_does_not_lock_a_live_leaders_row() {
    let test = TestDb::new().await.unwrap();
    let clock = real();
    let a = singletons(&test, &clock, "a");
    let b = singletons(&test, &clock, "b");
    let _leader = a.try_acquire("fx.one").await.unwrap().unwrap();
    let mut conn = test.connect_admin().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    query("SELECT 1 FROM jobs.singleton WHERE name = 'fx.one' FOR UPDATE")
        .execute(&mut *tx)
        .await
        .unwrap();
    // A statement that locks the live row waits for the admin transaction and times out here.
    let got = tokio::time::timeout(Duration::from_secs(5), b.try_acquire("fx.one"))
        .await
        .expect("the standby's attempt waited for the leader's row lock")
        .unwrap();
    assert!(got.is_none());
    tx.rollback().await.unwrap();
    assert_eq!(test_rows(&test).await, vec![("a".to_owned(), 1)]);
}

#[tokio::test]
async fn a_lease_taken_over_fires_only_its_own_token() {
    let test = TestDb::new().await.unwrap();
    let clock = real();
    let a = singletons(&test, &clock, "a");
    let one = a.try_acquire("fx.a").await.unwrap().unwrap();
    let two = a.try_acquire("fx.b").await.unwrap().unwrap();
    let three = a.try_acquire("fx.c").await.unwrap().unwrap();
    query("UPDATE jobs.singleton SET holder = 'thief', epoch = epoch + 1 WHERE name = 'fx.b'")
        .execute(test.admin())
        .await
        .unwrap();
    eventually(30, || two.lost().is_cancelled()).await;
    let moved = lease_micros(&test).await;
    // The other two leases keep being extended.
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let now = lease_micros(&test).await;
        if micros_of(&now, "fx.a") > micros_of(&moved, "fx.a")
            && micros_of(&now, "fx.c") > micros_of(&moved, "fx.c")
        {
            break;
        }
        assert!(Instant::now() < end, "the other leases were not extended");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(!one.lost().is_cancelled());
    assert!(!three.lost().is_cancelled());
    assert_eq!(
        test_rows(&test).await,
        vec![
            ("a".to_owned(), 1),
            ("thief".to_owned(), 2),
            ("a".to_owned(), 1)
        ]
    );
}

#[tokio::test]
async fn when_a_process_dies_a_standby_takes_over_every_lease() {
    struct Flag(Arc<AtomicUsize>);
    impl Drop for Flag {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let test = TestDb::new().await.unwrap();
    let clock = real();
    // A's lease is short, so it runs out soon after the crash; B's is long, so it never fences.
    let a = singletons_with(&test, &clock, "a", Duration::from_millis(600), BEAT);
    let b = singletons(&test, &clock, "b");
    let names = ["fx.a", "fx.b", "fx.c"];
    let (_stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let a_started = Arc::new(AtomicUsize::new(0));
    let a_dropped = Arc::new(AtomicUsize::new(0));
    let b_started = Arc::new(AtomicUsize::new(0));
    let spawn_run = |s: &Singletons, name: &str, started: &Arc<AtomicUsize>, dropped| {
        let (s, name) = (s.clone(), name.to_owned());
        let (started, dropped): (Arc<AtomicUsize>, Option<Arc<AtomicUsize>>) =
            (started.clone(), dropped);
        let mut rx = stop_rx.clone();
        tokio::spawn(async move {
            s.run(
                &name,
                async move {
                    let _ = rx.wait_for(|stop| *stop).await;
                },
                move |_leader: LeaderToken| {
                    let (started, dropped) = (started.clone(), dropped.clone());
                    async move {
                        started.fetch_add(1, Ordering::SeqCst);
                        let _flag = dropped.map(Flag);
                        std::future::pending::<()>().await;
                    }
                },
            )
            .await
        })
    };
    let a_runs: Vec<_> = names
        .iter()
        .map(|n| spawn_run(&a, n, &a_started, Some(a_dropped.clone())))
        .collect();
    eventually(30, || a_started.load(Ordering::SeqCst) == 3).await;
    let b_runs: Vec<_> = names
        .iter()
        .map(|n| spawn_run(&b, n, &b_started, None))
        .collect();
    tokio::time::sleep(POLL * 4).await;
    assert_eq!(b_started.load(Ordering::SeqCst), 0);
    // A crashes: its tasks end without a release, and nothing extends its leases any more.
    for run in &a_runs {
        run.abort();
    }
    for run in a_runs {
        let _ = run.await;
    }
    drop(a);
    eventually(30, || a_dropped.load(Ordering::SeqCst) == 3).await;
    eventually(30, || b_started.load(Ordering::SeqCst) == 3).await;
    let rows = test_rows(&test).await;
    assert_eq!(rows.len(), 3);
    for (holder, epoch) in rows {
        assert_eq!(holder, "b");
        assert!(epoch >= 2, "epoch {epoch}");
    }
    for run in b_runs {
        run.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn at_most_one_leader_per_name_across_three_processes_and_four_names() {
    let test = TestDb::new().await.unwrap();
    let clock = real();
    const NAMES: usize = 4;
    let in_flight: Arc<Vec<AtomicI64>> = Arc::new((0..NAMES).map(|_| AtomicI64::new(0)).collect());
    let max: Arc<Vec<AtomicI64>> = Arc::new((0..NAMES).map(|_| AtomicI64::new(0)).collect());
    let runs: Arc<Vec<AtomicUsize>> = Arc::new((0..NAMES).map(|_| AtomicUsize::new(0)).collect());
    let last_epoch: Arc<Vec<AtomicI64>> = Arc::new((0..NAMES).map(|_| AtomicI64::new(0)).collect());
    let epochs_grew = Arc::new(AtomicBool::new(true));
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let mut handles = Vec::new();
    for p in 0..3 {
        let s = singletons_with(
            &test,
            &clock,
            &format!("h{p}"),
            Duration::from_secs(2),
            BEAT,
        );
        for n in 0..NAMES {
            let s = s.clone();
            let (inf, mx, rn, le) = (
                in_flight.clone(),
                max.clone(),
                runs.clone(),
                last_epoch.clone(),
            );
            let grew = epochs_grew.clone();
            let mut rx = stop_rx.clone();
            handles.push(tokio::spawn(async move {
                s.run(
                    &format!("fx.{n}"),
                    async move {
                        let _ = rx.wait_for(|stop| *stop).await;
                    },
                    move |leader: LeaderToken| {
                        let (inf, mx, rn, le, grew) = (
                            inf.clone(),
                            mx.clone(),
                            rn.clone(),
                            le.clone(),
                            grew.clone(),
                        );
                        async move {
                            let now = inf[n].fetch_add(1, Ordering::SeqCst) + 1;
                            mx[n].fetch_max(now, Ordering::SeqCst);
                            rn[n].fetch_add(1, Ordering::SeqCst);
                            if le[n].fetch_max(leader.epoch(), Ordering::SeqCst) >= leader.epoch() {
                                grew.store(false, Ordering::SeqCst);
                            }
                            tokio::select! {
                                () = tokio::time::sleep(Duration::from_millis(60)) => {}
                                () = leader.stopping().cancelled() => {}
                            }
                            inf[n].fetch_sub(1, Ordering::SeqCst);
                        }
                    },
                )
                .await
            }));
        }
    }
    eventually(60, || runs.iter().all(|r| r.load(Ordering::SeqCst) >= 4)).await;
    stop_tx.send(true).unwrap();
    for h in handles {
        h.await.unwrap().unwrap();
    }
    for n in 0..NAMES {
        assert_eq!(max[n].load(Ordering::SeqCst), 1, "fx.{n}");
        assert_eq!(in_flight[n].load(Ordering::SeqCst), 0, "fx.{n}");
    }
    assert!(
        epochs_grew.load(Ordering::SeqCst),
        "a handover did not raise the epoch"
    );
    let rows = test_rows(&test).await;
    assert!(rows.iter().all(|(_, epoch)| *epoch >= 4), "{rows:?}");
}

#[tokio::test]
async fn a_released_lease_is_not_extended_by_the_process_heartbeat() {
    let test = TestDb::new().await.unwrap();
    let clock = real();
    let beat = Duration::from_millis(20);
    let a = singletons_with(&test, &clock, "a", LONG_TTL, beat);
    let released = a.try_acquire("fx.released").await.unwrap().unwrap();
    let _kept = a.try_acquire("fx.kept").await.unwrap().unwrap();
    a.release(&released).await.unwrap();
    let at_release = lease_micros(&test).await;
    tokio::time::sleep(beat * 10).await;
    let later = lease_micros(&test).await;
    assert_eq!(
        micros_of(&later, "fx.released"),
        micros_of(&at_release, "fx.released")
    );
    assert!(micros_of(&later, "fx.kept") > micros_of(&at_release, "fx.kept"));
}

#[tokio::test]
async fn a_process_without_leases_sends_no_heartbeat() {
    let test = TestDb::new().await.unwrap();
    let clock = real();
    let beat = Duration::from_millis(20);
    let a = singletons_with(&test, &clock, "a", LONG_TTL, beat);
    let capture = wrapt_testkit::statements::capture();
    tokio::time::sleep(beat * 5).await;
    // Having held and released its only lease, it beats for nothing either.
    let token = a.try_acquire("fx.one").await.unwrap().unwrap();
    a.release(&token).await.unwrap();
    drop(capture);
    let capture = wrapt_testkit::statements::capture();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let statements = capture.finish();
    assert_eq!(heartbeats(&statements), 0, "{statements:?}");
}

#[tokio::test]
async fn a_fenced_lease_is_not_renewed_by_the_heartbeat_in_flight() {
    let test = TestDb::new().await.unwrap();
    let clock = real();
    let a = singletons_with(&test, &clock, "a", TTL, BEAT);
    let one = a.try_acquire("fx.a").await.unwrap().unwrap();
    let two = a.try_acquire("fx.b").await.unwrap().unwrap();
    // The next heartbeat statement blocks on this row lock.
    let mut conn = test.connect_admin().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    query("SELECT 1 FROM jobs.singleton WHERE name = 'fx.b' FOR UPDATE")
        .execute(&mut *tx)
        .await
        .unwrap();
    let covered = lease_micros(&test).await;
    // Both leases fence while the heartbeat is blocked.
    eventually(30, || {
        one.lost().is_cancelled() && two.lost().is_cancelled()
    })
    .await;
    tx.commit().await.unwrap();
    tokio::time::sleep(BEAT * 4).await;
    assert_eq!(lease_micros(&test).await, covered, "a fenced lease moved");
    // A standby takes both once they expire.
    let b = singletons(&test, &clock, "b");
    for name in ["fx.a", "fx.b"] {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(token) = b.try_acquire(name).await.unwrap() {
                assert_eq!(token.epoch(), 2);
                std::mem::forget(token);
                break;
            }
            assert!(Instant::now() < end, "{name} was never acquired");
            tokio::time::sleep(POLL).await;
        }
    }
}

#[tokio::test]
async fn a_stale_token_does_not_unregister_a_newer_lease_of_the_same_name() {
    let test = TestDb::new().await.unwrap();
    let clock = real();
    let a = singletons(&test, &clock, "a");
    let old = a.try_acquire("fx.n").await.unwrap().unwrap();
    assert_eq!(old.epoch(), 1);
    a.release(&old).await.unwrap();
    let newer = loop {
        tokio::time::sleep(Duration::from_millis(5)).await;
        if let Some(token) = a.try_acquire("fx.n").await.unwrap() {
            break token;
        }
    };
    assert_eq!(newer.epoch(), 2);
    // Releasing the stale token again and dropping it leave the newer lease alone.
    a.release(&old).await.unwrap();
    drop(old);
    let before = lease_micros(&test).await;
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        if micros_of(&lease_micros(&test).await, "fx.n") > micros_of(&before, "fx.n") {
            break;
        }
        assert!(
            Instant::now() < end,
            "the newer lease is no longer extended"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(!newer.lost().is_cancelled());
    assert_eq!(test_rows(&test).await, vec![("a".to_owned(), 2)]);
}

/// How many heartbeat `UPDATE`s of `jobs.singleton` are active in the database, and how many of
/// them wait for a lock.
async fn active_heartbeats(test: &TestDb, waiting_only: bool) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity \
         WHERE query LIKE 'UPDATE jobs.singleton%' AND state = 'active' \
           AND pid <> pg_backend_pid() AND ($1 = false OR wait_event_type = 'Lock')",
    )
    .bind(waiting_only)
    .fetch_one(test.admin())
    .await
    .unwrap()
}

async fn wait_for_heartbeats(test: &TestDb, waiting_only: bool, want_some: bool) {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        if (active_heartbeats(test, waiting_only).await > 0) == want_some {
            return;
        }
        assert!(
            Instant::now() < end,
            "the heartbeat never reached the state"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn dropped_tokens_cancel_the_heartbeat_in_flight() {
    let test = TestDb::new().await.unwrap();
    let clock = real();
    let a = singletons(&test, &clock, "a");
    let one = a.try_acquire("fx.a").await.unwrap().unwrap();
    let two = a.try_acquire("fx.b").await.unwrap().unwrap();
    let mut conn = test.connect_admin().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    query("SELECT 1 FROM jobs.singleton WHERE name = 'fx.b' FOR UPDATE")
        .execute(&mut *tx)
        .await
        .unwrap();
    wait_for_heartbeats(&test, true, true).await;
    let before = lease_micros(&test).await;
    drop(one);
    drop(two);
    tx.commit().await.unwrap();
    wait_for_heartbeats(&test, false, false).await;
    tokio::time::sleep(BEAT * 4).await;
    assert_eq!(
        lease_micros(&test).await,
        before,
        "an abandoned lease was renewed by the heartbeat in flight"
    );
}
