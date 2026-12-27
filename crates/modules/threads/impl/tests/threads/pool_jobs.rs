//! The pool's jobs and the dispatcher (plan D3, D6, D11).

use wrapt_threads::seats::ProbeOutcome;
use wrapt_threads_api::{BucketSharing, ThreadStatus};

use crate::support::*;

async fn start_as(fx: &Fx, n: u128, goal: &str) -> wrapt_threads_api::Thread {
    fx.service
        .create(&fx.cx(member(n)), start_input(goal))
        .await
        .unwrap()
}

/// A pooled Claude seat that is cooling for an hour: the members are connected, so their threads
/// queue (OS5b-1 D5); [`ready`] makes it usable.
async fn cooling_seat(fx: &Fx, slots: i64) -> wrapt_threads_api::PoolBucket {
    let b = fx
        .seat(
            "claude-pool-01",
            BucketSharing::Pooled,
            None,
            slots,
            pooling::TOKEN_A,
        )
        .await;
    sqlx::query(
        "UPDATE threads.capacity_bucket SET status = 'cooling', cooling_until = $2 WHERE id = $1",
    )
    .bind(b.id.as_uuid())
    .bind(plus(fx.now(), 3600))
    .execute(fx.test.admin())
    .await
    .unwrap();
    b
}

/// The seat appears: it is usable now.
async fn ready(fx: &Fx, b: &wrapt_threads_api::PoolBucket) {
    sqlx::query(
        "UPDATE threads.capacity_bucket SET status = 'ok', cooling_until = NULL WHERE id = $1",
    )
    .bind(b.id.as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn queue_order(fx: &Fx) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT 'TH-' || number FROM threads.thread WHERE status <> 'queued' ORDER BY number",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn the_dispatcher_admits_oldest_first_and_interactive_before_loop_runs() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    // No free seat yet: three threads queue; the second is a loop run that queued before the
    // third.
    let seat = cooling_seat(&fx, 2).await;
    let t1 = start_as(&fx, 1, "one").await;
    let t2 = start_as(&fx, 2, "two (loop run)").await;
    let t3 = start_as(&fx, 5, "three").await;
    fx.exec(
        "UPDATE threads.thread SET kind = 'loop_run' WHERE id = $1",
        &t2.summary.key,
    )
    .await;
    assert!(queue_order(&fx).await.is_empty());
    // One seat appears: the oldest interactive thread goes first, the loop run waits behind
    // the younger interactive one.
    ready(&fx, &seat).await;
    assert_eq!(
        wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap(),
        2
    );
    assert_eq!(
        queue_order(&fx).await,
        vec![t1.summary.key.clone(), t3.summary.key.clone()]
    );
    let still = fx
        .service
        .get(&fx.cx(member(2)), &t2.summary.key)
        .await
        .unwrap();
    assert_eq!(still.summary.status, ThreadStatus::Queued);
    // Dispatching again changes nothing and emits no new queued events.
    let before = fx.events("threads.thread.queued").await.len();
    assert_eq!(
        wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap(),
        0
    );
    assert_eq!(fx.events("threads.thread.queued").await.len(), before);
}

#[tokio::test]
async fn the_dispatcher_respects_max_running_minus_loop_reserved() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    let seat = cooling_seat(&fx, 10).await;
    for n in 1..=4_u128 {
        start_as(&fx, 1 + n % 2, &format!("job {n}")).await;
    }
    ready(&fx, &seat).await;
    fx.set("threads.max_running", serde_json::json!(3)).await;
    fx.set("threads.loop_reserved", serde_json::json!(1)).await;
    // Interactive threads may use 3 - 1 = 2 slots; the reserve stays free for loop runs.
    assert_eq!(
        wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap(),
        2
    );
    assert_eq!(
        wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap(),
        0
    );
    // A loop run takes the reserved slot.
    fx.exec(
        "UPDATE threads.thread SET kind = 'loop_run' WHERE id = $1",
        "TH-3",
    )
    .await;
    assert_eq!(
        wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap(),
        1
    );
}

#[tokio::test]
async fn the_probe_marks_a_refused_seat_unhealthy_and_clears_it_when_it_recovers() {
    let fx = Fx::with_pool().await;
    let b = fx
        .seat(
            "claude-pool-01",
            BucketSharing::Pooled,
            None,
            2,
            pooling::TOKEN_A,
        )
        .await;
    let off = fx
        .seat(
            "claude-pool-02",
            BucketSharing::Pooled,
            None,
            2,
            pooling::TOKEN_B,
        )
        .await;
    fx.pool_service()
        .bucket_action(
            &fx.admin_cx(),
            off.id,
            wrapt_threads_api::BucketAction::Disable,
        )
        .await
        .unwrap();
    // Another failure kind only records last_error.
    fx.probe.answer(ProbeOutcome::Failed("timeout".into()));
    assert_eq!(
        wrapt_threads::pool::health::check_all(&fx.deps)
            .await
            .unwrap(),
        1
    );
    assert_eq!(fx.bucket_status(b.id).await, "ok");
    let err: Option<String> =
        sqlx::query_scalar("SELECT last_error FROM threads.capacity_bucket WHERE id = $1")
            .bind(b.id.as_uuid())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(err.as_deref(), Some("timeout"));
    // A refused credential: unhealthy, with an event.
    let events_before = fx.events("threads.bucket.status_changed").await.len();
    fx.probe.answer(ProbeOutcome::Refused);
    wrapt_threads::pool::health::check_all(&fx.deps)
        .await
        .unwrap();
    assert_eq!(fx.bucket_status(b.id).await, "unhealthy");
    assert_eq!(
        fx.events("threads.bucket.status_changed").await.len(),
        events_before + 1
    );
    // An unhealthy bucket leases nothing: with no other account, a new thread is refused
    // because the provider refused the sign-in (OS5b-1 D5).
    fx.accept_pooled().await;
    let refused = fx
        .service
        .create(&fx.cx(member(1)), start_input("x"))
        .await
        .unwrap_err();
    let wrapt_threads_api::ThreadsError::Invalid(errors) = refused else {
        panic!("expected a 422, got {refused:?}");
    };
    assert_eq!(errors[0].code, "sign_in_expired");
    // The same answer again emits no second event; recovery returns the bucket to ok.
    wrapt_threads::pool::health::check_all(&fx.deps)
        .await
        .unwrap();
    assert_eq!(
        fx.events("threads.bucket.status_changed").await.len(),
        events_before + 1
    );
    fx.probe.answer(ProbeOutcome::Healthy);
    wrapt_threads::pool::health::check_all(&fx.deps)
        .await
        .unwrap();
    assert_eq!(fx.bucket_status(b.id).await, "ok");
    // The disabled bucket was never probed (one call per run, three runs).
    assert_eq!(fx.probe.calls.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn check_now_probes_one_bucket_and_needs_a_key() {
    let fx = Fx::with_pool().await;
    let b = fx
        .seat(
            "claude-pool-01",
            BucketSharing::Pooled,
            None,
            2,
            pooling::TOKEN_A,
        )
        .await;
    fx.probe.answer(ProbeOutcome::Refused);
    let checked = fx
        .pool_service()
        .check_bucket(&fx.admin_cx(), b.id)
        .await
        .unwrap();
    assert_eq!(checked.status, wrapt_threads_api::BucketStatus::Unhealthy);
    assert!(checked.last_checked_at.is_some());
    assert!(checked.last_error.is_some());
}
