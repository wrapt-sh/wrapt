//! Why a queued thread waits (AG6d G1c): `queue_reason` on the thread detail.

use serde_json::json;
use wrapt_threads_api::{BucketSharing, QueueReason, ThreadStatus};

use crate::support::*;

async fn start_as(fx: &Fx, n: u128, goal: &str) -> wrapt_threads_api::Thread {
    fx.service
        .create(&fx.cx(member(n)), start_input(goal))
        .await
        .unwrap()
}

#[tokio::test]
async fn pooled_seats_without_an_acceptance_name_it_as_the_reason() {
    let fx = Fx::with_pool().await;
    fx.seat(
        "claude-pool-01",
        BucketSharing::Pooled,
        None,
        2,
        pooling::TOKEN_A,
    )
    .await;
    let t = start_as(&fx, 1, "no acceptance yet").await;
    assert_eq!(t.summary.status, ThreadStatus::Queued);
    assert_eq!(t.queue_reason, Some(QueueReason::PooledAcceptanceRequired));
    // The detail read says the same, and the reason follows the acceptance.
    let got = fx
        .service
        .get(&fx.cx(member(1)), &t.summary.key)
        .await
        .unwrap();
    assert_eq!(
        got.queue_reason,
        Some(QueueReason::PooledAcceptanceRequired)
    );
    fx.accept_pooled().await;
    let got = fx
        .service
        .get(&fx.cx(member(1)), &t.summary.key)
        .await
        .unwrap();
    assert_eq!(got.queue_reason, Some(QueueReason::NoFreeSeat));
}

#[tokio::test]
async fn a_leased_out_seat_is_no_free_seat() {
    let fx = Fx::with_pool().await;
    fx.seat(
        "claude-seat-01",
        BucketSharing::Personal,
        Some(1),
        1,
        pooling::TOKEN_A,
    )
    .await;
    let first = start_as(&fx, 1, "takes the only slot").await;
    assert_eq!(first.summary.status, ThreadStatus::Provisioning);
    assert_eq!(first.queue_reason, None);
    let second = start_as(&fx, 1, "waits").await;
    assert_eq!(second.summary.status, ThreadStatus::Queued);
    assert_eq!(second.queue_reason, Some(QueueReason::NoFreeSeat));
}

/// The person's only account cools: no free seat. (With no account at all the thread is refused
/// at create, OS5b-1 D5; `pool::no_bucket_refuses_the_thread`.)
#[tokio::test]
async fn a_cooling_account_is_no_free_seat() {
    let fx = Fx::with_pool().await;
    cooling_seat(&fx, 3).await;
    let t = start_as(&fx, 1, "nothing to lease").await;
    assert_eq!(t.summary.status, ThreadStatus::Queued);
    assert_eq!(t.queue_reason, Some(QueueReason::NoFreeSeat));
}

/// A personal Claude seat of member 1 that cools for an hour.
async fn cooling_seat(fx: &Fx, slots: i64) -> wrapt_threads_api::PoolBucket {
    let b = fx
        .seat(
            "claude-seat-01",
            BucketSharing::Personal,
            Some(1),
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

#[tokio::test]
async fn a_full_sandbox_cap_is_capacity_even_with_a_free_seat() {
    let fx = Fx::with_pool().await;
    fx.set("threads.max_running", json!(1)).await;
    fx.seat(
        "claude-seat-01",
        BucketSharing::Personal,
        Some(1),
        3,
        pooling::TOKEN_A,
    )
    .await;
    let first = start_as(&fx, 1, "takes the cap").await;
    assert_eq!(first.queue_reason, None);
    let second = start_as(&fx, 1, "over the cap").await;
    assert_eq!(second.summary.status, ThreadStatus::Queued);
    assert_eq!(second.queue_reason, Some(QueueReason::Capacity));
}

#[tokio::test]
async fn an_active_thread_has_no_reason() {
    let fx = Fx::with_pool().await;
    fx.seat(
        "claude-seat-01",
        BucketSharing::Personal,
        Some(1),
        1,
        pooling::TOKEN_A,
    )
    .await;
    let t = start_as(&fx, 1, "runs").await;
    assert_ne!(t.summary.status, ThreadStatus::Queued);
    assert_eq!(t.queue_reason, None);
    let v = serde_json::to_value(&t).unwrap();
    assert!(
        v.get("queue_reason")
            .is_some_and(serde_json::Value::is_null)
    );
}

// ---- the runner of the thread (OV4a) ---------------------------------------------------------

async fn on_runner(fx: &Fx, goal: &str, runner: &str) -> wrapt_threads_api::Thread {
    fx.service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": goal, "runner": runner})),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn a_full_runner_is_the_reason_before_the_seat_pool_is_asked() {
    // The runner's answer comes before the seat pool's.
    let fx = Fx::with_pool().await;
    fx.announce_with("lima", "k8s", "k8s:test/lima", json!({"max_running": 1}))
        .await;
    fx.live("lima").await;
    // One thread runs on lima, then the next one queues.
    fx.seat(
        "claude-seat-01",
        BucketSharing::Personal,
        Some(1),
        3,
        pooling::TOKEN_A,
    )
    .await;
    on_runner(&fx, "takes lima", "lima").await;
    let waits = on_runner(&fx, "waits for lima", "lima").await;
    assert_eq!(waits.queue_reason, Some(QueueReason::RunnerBusy));
}

#[tokio::test]
async fn the_cap_beats_an_offline_runner_and_an_offline_runner_beats_the_seat_pool() {
    let fx = Fx::with_pool().await;
    fx.set("threads.max_running", json!(1)).await;
    fx.announce_with("lima", "k8s", "k8s:test/lima", json!({}))
        .await;
    // Offline runner, no free seat: the runner is named, not the seat pool.
    let seat = cooling_seat(&fx, 3).await;
    let first = on_runner(&fx, "nobody home", "lima").await;
    assert_eq!(first.queue_reason, Some(QueueReason::RunnerOffline));
    // The instance cap full: capacity wins over the offline runner.
    fx.live("lima").await;
    sqlx::query(
        "UPDATE threads.capacity_bucket SET status = 'ok', cooling_until = NULL WHERE id = $1",
    )
    .bind(seat.id.as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let filler = on_runner(&fx, "fills the cap", "lima").await;
    assert_ne!(filler.summary.status, ThreadStatus::Queued);
    fx.expired("lima", 10).await;
    let got = fx
        .service
        .get(&fx.cx(member(1)), &first.summary.key)
        .await
        .unwrap();
    assert_eq!(got.queue_reason, Some(QueueReason::Capacity));
    assert_eq!(got.queue_runner, None);
}

#[tokio::test]
async fn the_start_dialog_preview_no_longer_judges_the_default_runner() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat(
        "claude-pool-01",
        BucketSharing::Pooled,
        None,
        2,
        pooling::TOKEN_A,
    )
    .await;
    let preview = || async {
        fx.service
            .options(&fx.cx(member(1)))
            .await
            .unwrap()
            .capacity[&wrapt_threads_api::ThreadAgent::Claude]
            .clone()
    };
    let free = preview().await;
    assert!(!free.would_queue);
    // The default runner loses its lease: the preview judges seats and the instance cap only
    // (OV4e D2); the runner part of the line comes from the picked runner's own state.
    fx.expired("default", 10).await;
    let offline = preview().await;
    assert!(!offline.would_queue);
    assert_eq!(offline.reason, None);
    assert_eq!(offline.message, "Starts now.");
}

#[tokio::test]
async fn the_start_dialog_preview_ignores_a_default_the_viewer_may_not_use() {
    use wrapt_threads::runner::{NewProfile, create_profile};
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat(
        "claude-pool-01",
        BucketSharing::Pooled,
        None,
        2,
        pooling::TOKEN_A,
    )
    .await;
    create_profile(
        &fx.deps,
        &NewProfile {
            name: "private".to_owned(),
            kind: "k8s".to_owned(),
            config: serde_json::json!({"namespace": "private"}),
            secret_refs: serde_json::json!({}),
            capabilities: serde_json::json!({"docker_in_thread": "unprivileged"}),
            backend_identity: Some("k8s:test/private".to_owned()),
            allowed_for: wrapt_threads_api::AllowedFor {
                mode: wrapt_threads_api::AllowedMode::Listed,
                users: vec![user(2).as_uuid()],
            },
            enabled: true,
            by: None,
        },
    )
    .await
    .unwrap();
    fx.live("private").await;
    fx.set("threads.default_runner", serde_json::json!("private"))
        .await;
    let preview = |n: u128| {
        let fx = &fx;
        async move {
            fx.service
                .options(&fx.cx(member(n)))
                .await
                .unwrap()
                .capacity[&wrapt_threads_api::ThreadAgent::Claude]
                .clone()
        }
    };
    // The picker says "You may not use private" (`RunnerRef.allowed`); the capacity line does not.
    let denied = preview(1).await;
    assert!(!denied.would_queue);
    assert_eq!(denied.reason, None);
    assert!(!preview(2).await.would_queue);
}

// ---- the runner's state and `runner_unavailable` (OV4e) --------------------------------------

#[tokio::test]
async fn every_runner_reason_names_the_runner_and_its_state() {
    use wrapt_threads_api::RunnerState;
    let fx = Fx::with_pool().await;
    fx.announce_with("lima", "k8s", "k8s:test/lima", json!({"max_running": 1}))
        .await;
    fx.seat(
        "claude-seat-01",
        BucketSharing::Personal,
        Some(1),
        3,
        pooling::TOKEN_A,
    )
    .await;
    // Offline: never connected.
    let offline = on_runner(&fx, "nobody home", "lima").await;
    assert_eq!(offline.queue_reason, Some(QueueReason::RunnerOffline));
    assert_eq!(
        offline.queue_runner.unwrap().state,
        Some(RunnerState::NeverSeen)
    );
    // Expired lease: offline.
    fx.expired("lima", 10).await;
    let got = fx
        .service
        .get(&fx.cx(member(1)), &offline.summary.key)
        .await
        .unwrap();
    assert_eq!(got.queue_runner.unwrap().state, Some(RunnerState::Offline));
    // Full: one thread runs on it.
    fx.live("lima").await;
    on_runner(&fx, "takes lima", "lima").await;
    let waits = on_runner(&fx, "waits for lima", "lima").await;
    assert_eq!(waits.queue_reason, Some(QueueReason::RunnerBusy));
    assert_eq!(waits.queue_runner.unwrap().state, Some(RunnerState::Full));
}

#[tokio::test]
async fn a_closed_runner_is_unavailable_for_a_thread_with_no_sandbox_but_not_for_a_pinned_one() {
    use wrapt_threads_api::RunnerState;
    let fx = Fx::with_pool().await;
    fx.seat(
        "claude-seat-01",
        BucketSharing::Personal,
        Some(1),
        3,
        pooling::TOKEN_A,
    )
    .await;
    fx.announce_with("lima", "k8s", "k8s:test/lima", json!({}))
        .await;
    fx.live("lima").await;
    // One thread pinned to lima and suspended; one that never started waits (the instance cap).
    let pinned = on_runner(&fx, "pinned", "lima").await;
    fx.report_sandbox(&pinned.summary.key, "suspended_hot")
        .await;
    fx.exec(
        "UPDATE threads.thread SET status = 'suspended' WHERE id = $1",
        &pinned.summary.key,
    )
    .await;
    fx.expired("lima", 10).await;
    let never_started = on_runner(&fx, "never started", "lima").await;
    assert_eq!(never_started.queue_reason, Some(QueueReason::RunnerOffline));
    sqlx::query("UPDATE threads.runner_profile SET enabled = false WHERE name = 'lima'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    // No sandbox row: the runner takes no new threads.
    let got = fx
        .service
        .get(&fx.cx(member(1)), &never_started.summary.key)
        .await
        .unwrap();
    assert_eq!(got.queue_reason, Some(QueueReason::RunnerUnavailable));
    assert_eq!(got.queue_runner.unwrap().state, Some(RunnerState::Disabled));
    // A pinned thread is never unavailable: its resume waits as offline.
    let resumed = fx
        .service
        .resume(&fx.cx(member(1)), &pinned.summary.key, None)
        .await
        .unwrap();
    assert_eq!(resumed.queue_reason, Some(QueueReason::RunnerOffline));
    assert_eq!(
        resumed.queue_runner.unwrap().state,
        Some(RunnerState::Disabled)
    );
}
