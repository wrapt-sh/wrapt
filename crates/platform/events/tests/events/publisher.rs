//! The publisher against a real database (plan T8). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use sqlx::postgres::PgListener;
use support::{
    E1, WIDGETS, big_db, ctx, fixture_events, insert_rows, ok, outbox_row, widget_draft,
};
use tokio::time::timeout;
use uuid::Uuid;
use wrapt_db::Tx;
use wrapt_events::feed::{CHANNEL, Payloads, read_after};
use wrapt_events::{PublisherConfig, SCHEMA};
use wrapt_testkit::TestDb;

type Row = (Uuid, i64, bool);

/// `(id, feed_seq, published_at is set)` for the published rows, by `feed_seq`.
async fn numbered(test: &TestDb) -> Vec<Row> {
    sqlx::query_as(
        "SELECT id, feed_seq, published_at IS NOT NULL FROM events.outbox \
         WHERE feed_seq IS NOT NULL ORDER BY feed_seq",
    )
    .fetch_all(test.admin())
    .await
    .unwrap()
}

async fn unpublished(test: &TestDb) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM events.outbox WHERE feed_seq IS NULL")
        .fetch_one(test.admin())
        .await
        .unwrap()
}

fn id(n: u128) -> String {
    Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0000 + n).to_string()
}

#[tokio::test]
async fn one_batch_numbers_rows_in_occurred_at_then_id_order() {
    let test = TestDb::new().await.unwrap();
    // Three writers' rows, inserted out of time order; two share an `occurred_at`.
    for (n, at) in [
        (3, "2026-01-01 10:00:02+00"),
        (2, "2026-01-01 10:00:01+00"),
        (5, "2026-01-01 10:00:01+00"),
        (1, "2026-01-01 10:00:03+00"),
    ] {
        ok(test.admin(), &outbox_row(&id(n), at)).await;
    }
    let publisher = fixture_events().publisher(test.db().clone(), ctx());
    let out = publisher.publish_batch().await.unwrap();
    assert_eq!(out.published, 4);
    let rows = numbered(&test).await;
    let order: Vec<Uuid> = rows.iter().map(|r| r.0).collect();
    let want: Vec<Uuid> = [2, 5, 3, 1]
        .into_iter()
        .map(|n| id(n).parse().unwrap())
        .collect();
    assert_eq!(order, want, "occurred_at, then id");
    assert!(rows.iter().all(|r| r.2), "published_at is set");
    assert_eq!(out.max_feed_seq, Some(rows.last().unwrap().1));
    // Nothing left: the next batch is empty.
    let again = publisher.publish_batch().await.unwrap();
    assert_eq!((again.published, again.max_feed_seq), (0, None));
    test.close().await.unwrap();
}

#[tokio::test]
async fn emitted_events_are_published_with_their_envelope() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    let cx = ctx();
    for _ in 0..3 {
        let mut tx = Tx::begin(test.db(), WIDGETS, &cx).await.unwrap();
        events.emit(&mut tx, widget_draft()).await.unwrap();
        tx.commit().await.unwrap();
    }
    let out = events
        .publisher(test.db().clone(), cx.clone())
        .publish_batch()
        .await
        .unwrap();
    assert_eq!(out.published, 3);
    let got = read_after(test.db(), &cx, 0, 10, Payloads::With)
        .await
        .unwrap();
    assert_eq!(got.len(), 3);
    assert_eq!(got[0].subject.id.to_string(), E1);
    test.close().await.unwrap();
}

#[tokio::test]
async fn batch_size_two_numbers_five_rows_in_three_batches() {
    let test = TestDb::new().await.unwrap();
    insert_rows(test.admin(), 5).await;
    let publisher = fixture_events().publisher_with_config(
        test.db().clone(),
        ctx(),
        PublisherConfig {
            batch_size: 2,
            ..PublisherConfig::default()
        },
    );
    let mut sizes = Vec::new();
    let mut maxes = Vec::new();
    for _ in 0..4 {
        let o = publisher.publish_batch().await.unwrap();
        sizes.push(o.published);
        maxes.push(o.max_feed_seq);
    }
    assert_eq!(sizes, [2, 2, 1, 0]);
    // Each batch after the previous.
    assert!(maxes[0] < maxes[1] && maxes[1] < maxes[2], "{maxes:?}");
    let rows = numbered(&test).await;
    assert_eq!(rows.len(), 5);
    // The oldest rows come first: `insert_rows` makes row i i seconds old.
    let ages: Vec<f64> = sqlx::query_scalar(
        "SELECT extract(epoch FROM now() - occurred_at)::float8 FROM events.outbox \
         ORDER BY feed_seq",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert!(ages.windows(2).all(|w| w[0] > w[1]), "{ages:?}");
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_rolled_back_batch_leaves_a_gap_later_batches_skip() {
    let test = TestDb::new().await.unwrap();
    insert_rows(test.admin(), 3).await;
    let cx = ctx();
    // Number inside a transaction and roll it back: the rows stay unnumbered, the sequence moved.
    let mut tx = Tx::begin(test.db(), SCHEMA, &cx).await.unwrap();
    let n = sqlx::query(
        "UPDATE events.outbox SET feed_seq = nextval('events.feed_seq'), published_at = now() \
         WHERE feed_seq IS NULL",
    )
    .execute(&mut *tx)
    .await
    .unwrap()
    .rows_affected();
    assert_eq!(n, 3);
    tx.rollback().await.unwrap();
    assert_eq!(unpublished(&test).await, 3);
    let out = fixture_events()
        .publisher(test.db().clone(), cx)
        .publish_batch()
        .await
        .unwrap();
    assert_eq!(out.published, 3);
    let seqs: Vec<i64> = numbered(&test).await.iter().map(|r| r.1).collect();
    assert_eq!(
        seqs,
        [4, 5, 6],
        "1 to 3 were consumed by the rolled-back batch"
    );
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_listener_receives_the_batchs_highest_feed_seq() {
    let test = TestDb::new().await.unwrap();
    let mut listener = PgListener::connect_with(test.admin()).await.unwrap();
    listener.listen(CHANNEL).await.unwrap();
    insert_rows(test.admin(), 3).await;
    let out = fixture_events()
        .publisher(test.db().clone(), ctx())
        .publish_batch()
        .await
        .unwrap();
    let n = timeout(Duration::from_secs(5), listener.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(n.channel(), CHANNEL);
    assert_eq!(n.payload(), out.max_feed_seq.unwrap().to_string());
    // An empty batch notifies nothing.
    fixture_events()
        .publisher(test.db().clone(), ctx())
        .publish_batch()
        .await
        .unwrap();
    assert!(
        timeout(Duration::from_millis(200), listener.recv())
            .await
            .is_err()
    );
    drop(listener);
    test.close().await.unwrap();
}

#[tokio::test]
async fn publish_lag_is_set_after_a_batch() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    assert!(events.metrics().snapshot().publish_lag_seconds.abs() < f64::EPSILON);
    ok(test.admin(), &outbox_row(&id(1), "2020-01-01 00:00:00+00")).await;
    ok(
        test.admin(),
        "UPDATE events.outbox SET occurred_at = now() - interval '1 hour'",
    )
    .await;
    events
        .publisher(test.db().clone(), ctx())
        .publish_batch()
        .await
        .unwrap();
    let lag = events.metrics().snapshot().publish_lag_seconds;
    assert!((3600.0..3700.0).contains(&lag), "{lag}");
    test.close().await.unwrap();
}

#[tokio::test]
async fn run_returns_ok_on_shutdown_after_committing_its_batch() {
    let test = TestDb::new().await.unwrap();
    insert_rows(test.admin(), 5).await;
    let publisher = fixture_events().publisher(test.db().clone(), ctx());
    let started = Instant::now();
    // Shutdown is already signalled: the first batch still runs to its commit.
    timeout(
        Duration::from_secs(5),
        publisher.run(std::future::ready(())),
    )
    .await
    .expect("returns within five seconds")
    .unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(unpublished(&test).await, 0);
    test.close().await.unwrap();
}

#[tokio::test]
async fn run_stops_during_the_idle_wait_and_keeps_publishing_until_then() {
    let test = TestDb::new().await.unwrap();
    insert_rows(test.admin(), 3).await;
    let publisher = fixture_events().publisher_with_config(
        test.db().clone(),
        ctx(),
        PublisherConfig {
            idle_poll: Duration::from_secs(30),
            ..PublisherConfig::default()
        },
    );
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(publisher.run(async move {
        let _ = stopped.await;
    }));
    // The first batch runs at once; then the loop sleeps for 30 s.
    for _ in 0..200 {
        if unpublished(&test).await == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(unpublished(&test).await, 0);
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), task)
        .await
        .expect("returns within five seconds")
        .unwrap()
        .unwrap();
    test.close().await.unwrap();
}

#[tokio::test]
async fn run_keeps_going_after_a_database_error() {
    let test = TestDb::new().await.unwrap();
    insert_rows(test.admin(), 2).await;
    // A publisher whose first transaction fails: the table is renamed away, then restored.
    ok(
        test.admin(),
        "ALTER TABLE events.outbox RENAME TO outbox_away",
    )
    .await;
    let publisher = fixture_events().publisher_with_config(
        test.db().clone(),
        ctx(),
        PublisherConfig {
            idle_poll: Duration::from_millis(20),
            ..PublisherConfig::default()
        },
    );
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(publisher.run(async move {
        let _ = stopped.await;
    }));
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!task.is_finished(), "an error does not end the loop");
    ok(
        test.admin(),
        "ALTER TABLE events.outbox_away RENAME TO outbox",
    )
    .await;
    for _ in 0..200 {
        if unpublished(&test).await == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        unpublished(&test).await,
        0,
        "published after the error cleared"
    );
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    test.close().await.unwrap();
}

/// A small xorshift generator: the writers' sleeps need no `rand` dependency.
struct Xor(u64);

impl Xor {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

#[tokio::test]
async fn concurrent_commits_never_appear_behind_a_reader() {
    const WRITERS: u64 = 8;
    const PER_WRITER: u64 = 25;
    let test = TestDb::new().await.unwrap();
    let db = big_db(&test, 16);
    let events = fixture_events();
    let cx = ctx();

    let writers_done = Arc::new(AtomicBool::new(false));
    let publisher_done = Arc::new(AtomicBool::new(false));

    let mut writers = Vec::new();
    for w in 0..WRITERS {
        let (db, events, cx) = (db.clone(), events.clone(), cx.clone());
        writers.push(tokio::spawn(async move {
            let mut rng = Xor(0x9E37_79B9_7F4A_7C15 ^ (w + 1).wrapping_mul(0x1234_5678_9ABC_DEF1));
            let mut ids = Vec::new();
            for _ in 0..PER_WRITER {
                let mut tx = Tx::begin(&db, WIDGETS, &cx).await.unwrap();
                let id = events.emit(&mut tx, widget_draft()).await.unwrap();
                // Commit order differs from `occurred_at` order because of this sleep.
                tokio::time::sleep(Duration::from_millis(rng.next() % 6)).await;
                tx.commit().await.unwrap();
                ids.push(id);
            }
            ids
        }));
    }

    let publisher = {
        let p = events.publisher_with_config(
            db.clone(),
            cx.clone(),
            PublisherConfig {
                batch_size: 7,
                ..PublisherConfig::default()
            },
        );
        let (writers_done, publisher_done) = (writers_done.clone(), publisher_done.clone());
        tokio::spawn(async move {
            loop {
                let last_round = writers_done.load(Ordering::SeqCst);
                let out = p.publish_batch().await.unwrap();
                if out.published == 0 {
                    if last_round {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            }
            publisher_done.store(true, Ordering::SeqCst);
        })
    };

    let reader = {
        let (db, cx, publisher_done) = (db.clone(), cx.clone(), publisher_done.clone());
        tokio::spawn(async move {
            let mut seen = Vec::new();
            let mut last = 0_i64;
            loop {
                let finished = publisher_done.load(Ordering::SeqCst);
                let got = read_after(&db, &cx, last, 10, Payloads::Without)
                    .await
                    .unwrap();
                if got.is_empty() {
                    if finished {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                    continue;
                }
                for e in got {
                    last = e.feed_seq;
                    seen.push((e.id, e.feed_seq));
                }
            }
            seen
        })
    };

    let mut committed = Vec::new();
    for w in writers {
        committed.extend(w.await.unwrap());
    }
    writers_done.store(true, Ordering::SeqCst);
    publisher.await.unwrap();
    let seen = reader.await.unwrap();

    let total = usize::try_from(WRITERS * PER_WRITER).unwrap();
    assert_eq!(committed.len(), total);

    // Every committed event has exactly one feed_seq.
    let (rows, distinct): (i64, i64) =
        sqlx::query_as("SELECT count(feed_seq), count(DISTINCT feed_seq) FROM events.outbox")
            .fetch_one(test.admin())
            .await
            .unwrap();
    assert_eq!(
        (rows, distinct),
        (i64::try_from(total).unwrap(), i64::try_from(total).unwrap())
    );
    assert_eq!(unpublished(&test).await, 0);

    // The reader saw each event once, in strictly increasing feed_seq order.
    assert_eq!(seen.len(), total);
    assert!(
        seen.windows(2).all(|w| w[0].1 < w[1].1),
        "strictly increasing"
    );
    let mut seen_ids: Vec<_> = seen.iter().map(|s| s.0).collect();
    seen_ids.sort();
    let mut committed_ids = committed;
    committed_ids.sort();
    assert_eq!(seen_ids, committed_ids);

    // Within a batch (one published_at), feed_seq follows (occurred_at, id).
    let batches: Vec<(i64, Uuid, i64, i64)> = sqlx::query_as(
        "SELECT feed_seq, id, (extract(epoch FROM occurred_at) * 1000000)::bigint, \
         (extract(epoch FROM published_at) * 1000000)::bigint FROM events.outbox \
         ORDER BY feed_seq",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    let mut groups = 0;
    for w in batches.windows(2) {
        if w[0].3 == w[1].3 {
            assert!(
                (w[0].2, w[0].1) <= (w[1].2, w[1].1),
                "{:?} before {:?}",
                w[0],
                w[1]
            );
        } else {
            groups += 1;
        }
    }
    assert!(
        groups >= total / 7 / 2,
        "the publisher really batched: {groups} batches"
    );
    test.close().await.unwrap();
}

#[tokio::test]
async fn two_publishers_never_number_a_row_twice() {
    let test = TestDb::new().await.unwrap();
    let db = big_db(&test, 8);
    insert_rows(test.admin(), 120).await;
    let events = fixture_events();
    let config = PublisherConfig {
        batch_size: 10,
        ..PublisherConfig::default()
    };
    let mut tasks = Vec::new();
    for _ in 0..2 {
        let p = events.publisher_with_config(db.clone(), ctx(), config);
        tasks.push(tokio::spawn(async move {
            let mut published = 0;
            loop {
                let out = p.publish_batch().await.unwrap();
                if out.published == 0 {
                    return published;
                }
                published += out.published;
            }
        }));
    }
    let mut total = 0;
    for t in tasks {
        total += t.await.unwrap();
    }
    assert_eq!(total, 120, "together they publish every row, each once");
    let (rows, with_seq, distinct): (i64, i64, i64) = sqlx::query_as(
        "SELECT count(*), count(feed_seq), count(DISTINCT feed_seq) FROM events.outbox",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!((rows, with_seq, distinct), (120, 120, 120));
    let before = numbered(&test).await;
    events.publisher(db, ctx()).publish_batch().await.unwrap();
    assert_eq!(numbered(&test).await, before, "feed_seq never changes");
    test.close().await.unwrap();
}
