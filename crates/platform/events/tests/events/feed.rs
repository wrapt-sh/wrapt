//! The feed reader and listener against a real database (plan T9). Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use serde_json::{Value, json};
use support::{WIDGETS, ctx, fixture_events, widget_draft};
use tokio::time::timeout;
use wrapt_db::Tx;
use wrapt_events::feed::{CHANNEL, LISTENER_APPLICATION_NAME, Payloads, head, read_after};
use wrapt_events::{Events, FeedListener};
use wrapt_testkit::TestDb;

async fn emit_and_publish(test: &TestDb, events: &Events, n: usize) -> Option<i64> {
    let cx = ctx();
    for _ in 0..n {
        let mut tx = Tx::begin(test.db(), WIDGETS, &cx).await.unwrap();
        events.emit(&mut tx, widget_draft()).await.unwrap();
        tx.commit().await.unwrap();
    }
    events
        .publisher(test.db().clone(), cx)
        .publish_batch()
        .await
        .unwrap()
        .max_feed_seq
}

#[test]
fn the_channel_is_events_feed() {
    assert_eq!(CHANNEL, "events_feed");
}

#[tokio::test]
async fn head_is_none_when_empty_and_the_maximum_after_publishing() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    assert_eq!(head(test.db(), &ctx()).await.unwrap(), None);
    // Unpublished rows are not on the feed.
    let cx = ctx();
    let mut tx = Tx::begin(test.db(), WIDGETS, &cx).await.unwrap();
    events.emit(&mut tx, widget_draft()).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(head(test.db(), &cx).await.unwrap(), None);
    let max = emit_and_publish(&test, &events, 2).await;
    assert!(max.is_some());
    assert_eq!(head(test.db(), &cx).await.unwrap(), max);
    test.close().await.unwrap();
}

#[tokio::test]
async fn read_after_respects_order_limit_and_the_payload_choice() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    let cx = ctx();
    let max = emit_and_publish(&test, &events, 5).await.unwrap();

    let all = read_after(test.db(), &cx, 0, 100, Payloads::With)
        .await
        .unwrap();
    assert_eq!(all.len(), 5);
    assert!(all.windows(2).all(|w| w[0].feed_seq < w[1].feed_seq));
    assert_eq!(all.last().unwrap().feed_seq, max);
    for e in &all {
        assert_eq!(e.payload, json!({"title": "A widget"}));
        assert_eq!(e.event_type, support::WIDGET_CREATED);
        assert_eq!(e.schema_version, 1);
        assert!(e.known);
        assert_eq!(e.subject.reference.to_string(), "WG-1");
    }

    let first_two = read_after(test.db(), &cx, 0, 2, Payloads::With)
        .await
        .unwrap();
    assert_eq!(first_two, all[..2]);
    let rest = read_after(test.db(), &cx, first_two[1].feed_seq, 100, Payloads::With)
        .await
        .unwrap();
    assert_eq!(rest, all[2..]);
    assert!(
        read_after(test.db(), &cx, max, 100, Payloads::With)
            .await
            .unwrap()
            .is_empty()
    );

    let bare = read_after(test.db(), &cx, 0, 100, Payloads::Without)
        .await
        .unwrap();
    assert_eq!(bare.len(), 5);
    assert!(bare.iter().all(|e| e.payload == Value::Null));
    for (a, b) in bare.iter().zip(&all) {
        assert_eq!((a.id, a.feed_seq, &a.actor), (b.id, b.feed_seq, &b.actor));
    }
    test.close().await.unwrap();
}

async fn listener_backends(test: &TestDb) -> Vec<i32> {
    sqlx::query_scalar(
        "SELECT pid FROM pg_stat_activity \
         WHERE datname = current_database() AND application_name = $1 ORDER BY pid",
    )
    .bind(LISTENER_APPLICATION_NAME)
    .fetch_all(test.admin())
    .await
    .unwrap()
}

async fn wait_for_head(rx: &mut tokio::sync::watch::Receiver<i64>, seq: i64) {
    timeout(Duration::from_secs(5), rx.wait_for(|v| *v >= seq))
        .await
        .expect("the listener published the head in time")
        .unwrap();
}

#[tokio::test]
async fn the_listener_publishes_the_new_head_after_a_batch_and_stops_on_shutdown() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (mut rx, task) = FeedListener::spawn(test.db(), ctx(), async move {
        let _ = stopped.await;
    });
    assert_eq!(*rx.borrow(), 0);
    let max = emit_and_publish(&test, &events, 3).await.unwrap();
    wait_for_head(&mut rx, max).await;
    assert_eq!(*rx.borrow(), max);
    let max2 = emit_and_publish(&test, &events, 2).await.unwrap();
    wait_for_head(&mut rx, max2).await;
    assert!(max2 > max, "monotonic");

    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_listener_started_late_publishes_the_existing_head() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    let max = emit_and_publish(&test, &events, 2).await.unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (mut rx, task) = FeedListener::spawn(test.db(), ctx(), async move {
        let _ = stopped.await;
    });
    wait_for_head(&mut rx, max).await;
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    test.close().await.unwrap();
}

#[tokio::test]
async fn the_listener_survives_its_backend_being_terminated() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (mut rx, task) = FeedListener::spawn(test.db(), ctx(), async move {
        let _ = stopped.await;
    });
    let max = emit_and_publish(&test, &events, 1).await.unwrap();
    wait_for_head(&mut rx, max).await;

    let old = listener_backends(&test).await;
    assert_eq!(old.len(), 1, "one listener connection: {old:?}");
    let killed: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)")
        .bind(old[0])
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert!(killed);

    // Published while the listener may still be reconnecting: covered by the head read.
    let max2 = emit_and_publish(&test, &events, 2).await.unwrap();
    wait_for_head(&mut rx, max2).await;

    // It has a new connection, and notifications arrive on it.
    let mut fresh = Vec::new();
    for _ in 0..100 {
        fresh = listener_backends(&test).await;
        if fresh.len() == 1 && fresh[0] != old[0] {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(fresh.len() == 1 && fresh[0] != old[0], "{fresh:?}");
    let max3 = emit_and_publish(&test, &events, 1).await.unwrap();
    wait_for_head(&mut rx, max3).await;

    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    test.close().await.unwrap();
}

// ---------------------------------------------------------------------------------------------
// The typed wake (perf audit F9).

mod typed {
    use std::time::Duration;

    use support::wired::{
        Seen, Wired, consumer, cursor, emit_gadget, emit_widget, events_with, eventually,
        listener_backends, notify, number_silently, publish,
    };
    use support::{GADGET_UPDATED, WIDGET_CREATED};

    use super::*;

    const TEN_MINUTES: Duration = Duration::from_secs(600);

    /// A notification lost while the listener reconnects is covered by the wake after the
    /// reconnection, not by a poll.
    #[tokio::test]
    async fn a_lost_notification_is_covered_by_the_reconnect_wake() {
        let test = TestDb::new().await.unwrap();
        let seen = Seen::new();
        let events = events_with(vec![consumer("fx.a", &[WIDGET_CREATED], &seen)], None);
        let mut wired = Wired::new();
        wired.listener(&test);
        wired.runner(&test, &events, "fx.a", TEN_MINUTES);
        wired.settle(&test, &["fx.a"]).await;

        let old = listener_backends(&test).await;
        assert_eq!(old.len(), 1);
        let killed: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)")
            .bind(old[0])
            .fetch_one(test.admin())
            .await
            .unwrap();
        assert!(killed);
        emit_widget(&test, &events).await;
        let head = publish(&test, &events).await;
        eventually("the consumer handled the event", || async {
            seen.handled() == [head]
        })
        .await;
        wired.stop().await;
        test.close().await.unwrap();
    }

    /// An older publisher sends only the bare `events_feed`: every consumer steps.
    #[tokio::test]
    async fn an_older_publishers_bare_notification_wakes_every_consumer() {
        let test = TestDb::new().await.unwrap();
        let x = Seen::new();
        let y = Seen::new();
        let events = events_with(
            vec![
                consumer("fx.x", &[GADGET_UPDATED], &x),
                consumer("fx.y", &[WIDGET_CREATED], &y),
            ],
            None,
        );
        let mut wired = Wired::new();
        wired.listener(&test);
        wired.runner(&test, &events, "fx.x", TEN_MINUTES);
        wired.runner(&test, &events, "fx.y", TEN_MINUTES);
        wired.settle(&test, &["fx.x", "fx.y"]).await;

        emit_gadget(&test, &events).await;
        let seq = number_silently(&test).await;
        notify(&test, CHANNEL, &seq.to_string()).await;
        eventually("X handled the event", || async { x.handled() == [seq] }).await;
        eventually("Y stepped over it", || async {
            cursor(&test, "fx.y").await == Some(seq)
        })
        .await;
        wired.stop().await;
        test.close().await.unwrap();
    }

    /// Mixed-version handover: a typed batch for a higher `seq` was heard; an older publisher's
    /// late bare notification for a lower `seq` must still wake everyone.
    #[tokio::test]
    async fn a_bare_notification_after_a_higher_typed_one_still_wakes_everyone() {
        let test = TestDb::new().await.unwrap();
        let x = Seen::new();
        let y = Seen::new();
        let events = events_with(
            vec![
                consumer("fx.x", &[GADGET_UPDATED], &x),
                consumer("fx.y", &[WIDGET_CREATED], &y),
            ],
            None,
        );
        let mut wired = Wired::new();
        wired.listener(&test);
        wired.runner(&test, &events, "fx.x", TEN_MINUTES);
        wired.runner(&test, &events, "fx.y", TEN_MINUTES);
        wired.settle(&test, &["fx.x", "fx.y"]).await;

        emit_gadget(&test, &events).await;
        let low = number_silently(&test).await;
        emit_widget(&test, &events).await;
        let high = number_silently(&test).await;
        assert!(high > low);
        // The newer publisher's batch for the widget: typed, then bare.
        notify(
            &test,
            "events_wake",
            &format!(r#"{{"seq":{high},"types":["{WIDGET_CREATED}"]}}"#),
        )
        .await;
        notify(&test, CHANNEL, &high.to_string()).await;
        eventually("Y handled its event", || async { y.handled() == [high] }).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(x.handled().is_empty(), "X was not woken by the Y batch");

        // The older publisher's late bare notification for the lower seq.
        notify(&test, CHANNEL, &low.to_string()).await;
        eventually("X handled the older event", || async {
            x.handled() == [low]
        })
        .await;
        wired.stop().await;
        test.close().await.unwrap();
    }
}

// ---------------------------------------------------------------------------------------------
// The job wake on the same listener connection (plan T3).

mod jobs_wake {
    use std::time::Duration;

    use support::WIDGET_CREATED;
    use support::wired::{
        Seen, Wired, consumer, emit_widget, events_with, eventually, listener_backends, notify,
        number_silently,
    };
    use wrapt_jobs::{JobWakes, WAKE_CHANNEL};

    use super::*;

    const TEN_MINUTES: Duration = Duration::from_secs(600);

    async fn woken(wakes: &JobWakes, queue: &str, within: Duration) -> bool {
        let notify = wakes.notify_for(queue);
        timeout(within, notify.notified()).await.is_ok()
    }

    /// L1: a `jobs_wake` payload wakes its queue through the one listener connection, and does
    /// not wake consumers.
    #[tokio::test]
    async fn a_jobs_wake_notification_wakes_the_queue_on_the_single_connection() {
        let test = TestDb::new().await.unwrap();
        let seen = Seen::new();
        let events = events_with(vec![consumer("fx.a", &[WIDGET_CREATED], &seen)], None);
        let jobs = JobWakes::new();
        let _ = jobs.notify_for("default");
        let _ = jobs.notify_for("other");
        let mut wired = Wired::new();
        wired.with_jobs(jobs.clone());
        wired.listener(&test);
        wired.runner(&test, &events, "fx.a", TEN_MINUTES);
        wired.settle(&test, &["fx.a"]).await;
        // The start-up wake of every queue is a stored permit: drain it.
        assert!(woken(&jobs, "default", Duration::from_secs(5)).await);
        assert!(woken(&jobs, "other", Duration::from_secs(5)).await);
        assert!(!woken(&jobs, "default", Duration::from_millis(300)).await);

        // A row the consumer has not seen: a wake of the consumer would handle it.
        emit_widget(&test, &events).await;
        let _ = number_silently(&test).await;
        notify(&test, WAKE_CHANNEL, "default").await;
        assert!(woken(&jobs, "default", Duration::from_secs(10)).await);
        assert!(!woken(&jobs, "other", Duration::from_millis(300)).await);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            seen.handled().is_empty(),
            "a jobs wake does not wake consumers"
        );
        assert_eq!(listener_backends(&test).await.len(), 1);
        wired.stop().await;
        test.close().await.unwrap();
    }

    /// L2: after the listener reconnects, every queue is woken.
    #[tokio::test]
    async fn a_reconnect_wakes_every_queue() {
        let test = TestDb::new().await.unwrap();
        let jobs = JobWakes::new();
        let _ = jobs.notify_for("default");
        let _ = jobs.notify_for("other");
        let mut wired = Wired::new();
        wired.with_jobs(jobs.clone());
        wired.listener(&test);
        wired.settle(&test, &[]).await;
        assert!(woken(&jobs, "default", Duration::from_secs(5)).await);
        assert!(woken(&jobs, "other", Duration::from_secs(5)).await);
        assert!(!woken(&jobs, "default", Duration::from_millis(300)).await);

        let old = listener_backends(&test).await;
        assert_eq!(old.len(), 1);
        let killed: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)")
            .bind(old[0])
            .fetch_one(test.admin())
            .await
            .unwrap();
        assert!(killed);
        assert!(woken(&jobs, "default", Duration::from_secs(20)).await);
        assert!(woken(&jobs, "other", Duration::from_secs(20)).await);
        eventually("a new connection", || async {
            let now = listener_backends(&test).await;
            now.len() == 1 && now[0] != old[0]
        })
        .await;
        wired.stop().await;
        test.close().await.unwrap();
    }

    /// L3: without `with_jobs` the listener does not listen to `jobs_wake`: the channel is not
    /// read as a bare `events_feed` either, so no consumer is woken by it.
    #[tokio::test]
    async fn without_jobs_the_channel_is_not_listened_to() {
        let test = TestDb::new().await.unwrap();
        let seen = Seen::new();
        let events = events_with(vec![consumer("fx.a", &[WIDGET_CREATED], &seen)], None);
        let mut wired = Wired::new();
        wired.listener(&test);
        wired.runner(&test, &events, "fx.a", TEN_MINUTES);
        wired.settle(&test, &["fx.a"]).await;
        emit_widget(&test, &events).await;
        let _ = number_silently(&test).await;
        notify(&test, WAKE_CHANNEL, "default").await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(seen.handled().is_empty());
        // Control: the same row is handled once an events notification arrives.
        notify(&test, "events_wake", r#"{"consumers":["fx.a"]}"#).await;
        eventually("the consumer handled the row", || async {
            seen.handled().len() == 1
        })
        .await;
        wired.stop().await;
        test.close().await.unwrap();
    }
}
