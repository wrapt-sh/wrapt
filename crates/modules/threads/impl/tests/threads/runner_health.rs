//! OV4a group B: runner health from the lease, per-runner capacity and honest queueing
//! (ADR-0117 section 5, plan D1 and D2).

use serde_json::{Value, json};
use wrapt_threads::LateThreads;
use wrapt_threads_api::{
    BucketSharing, QueueReason, RunnerHealth, RunnerProfile, ThreadStatus, ThreadsRunnerAdmin,
};

use crate::support::*;

fn admin_service(fx: &Fx) -> std::sync::Arc<dyn ThreadsRunnerAdmin> {
    let late = LateThreads::new();
    late.set(fx.deps.clone());
    late.runner_admin().unwrap()
}

async fn listed(fx: &Fx, name: &str) -> RunnerProfile {
    admin_service(fx)
        .list_runners(&fx.admin_cx())
        .await
        .unwrap()
        .items
        .into_iter()
        .find(|p| p.name == name)
        .unwrap()
}

async fn announce(fx: &Fx, name: &str, capabilities: Value) {
    fx.announce_with(name, "k8s", &format!("k8s:test/{name}"), capabilities)
        .await;
}

async fn start_on(fx: &Fx, goal: &str, runner: &str) -> wrapt_threads_api::Thread {
    fx.service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": goal, "runner": runner})),
        )
        .await
        .unwrap()
}

async fn get(fx: &Fx, key: &str) -> wrapt_threads_api::Thread {
    fx.service.get(&fx.cx(member(1)), key).await.unwrap()
}

async fn pool_leases(fx: &Fx, key: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM threads.pool_lease l JOIN threads.thread t ON t.id = l.thread_id
         WHERE t.number = $1",
    )
    .bind(number_of(key))
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

/// The thread ends its run: the sandbox is suspended and the thread no longer holds the slot.
async fn free(fx: &Fx, key: &str) {
    fx.report_sandbox(key, "suspended_hot").await;
    fx.exec(
        "UPDATE threads.thread SET status = 'suspended' WHERE id = $1",
        key,
    )
    .await;
}

#[tokio::test]
async fn health_follows_the_lease_age() {
    let fx = Fx::new().await;
    announce(&fx, "lima", json!({"docker_in_thread": "unprivileged"})).await;

    // No lease row: nobody polled it yet.
    let p = listed(&fx, "lima").await;
    assert_eq!(p.health, RunnerHealth::NeverSeen);
    assert_eq!(p.last_seen, None);

    // A renewal now: online for 90 seconds minus one.
    let renewed = fx.now();
    fx.lease_times("lima", renewed, plus(renewed, 90)).await;
    fx.advance(89);
    let p = listed(&fx, "lima").await;
    assert_eq!(p.health, RunnerHealth::Online);
    assert_eq!(p.last_seen, Some(renewed));

    // At the TTL it is offline, and last_seen is the last renewal.
    fx.advance(1);
    let p = listed(&fx, "lima").await;
    assert_eq!(p.health, RunnerHealth::Offline);
    assert_eq!(p.last_seen, Some(renewed));

    // A disabled profile shows as disabled whatever its lease says.
    fx.live("lima").await;
    sqlx::query("UPDATE threads.runner_profile SET enabled = false WHERE name = 'lima'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(listed(&fx, "lima").await.health, RunnerHealth::Disabled);
}

#[tokio::test]
async fn the_admin_list_shows_running_and_the_announced_cap() {
    let fx = Fx::new().await;
    announce(&fx, "lima", json!({"max_running": 2})).await;
    announce(&fx, "open", json!({"docker_in_thread": "unprivileged"})).await;
    fx.live("lima").await;
    fx.live("open").await;
    start_on(&fx, "one", "lima").await;
    let p = listed(&fx, "lima").await;
    assert_eq!((p.running, p.max_running), (1, Some(2)));
    let p = listed(&fx, "open").await;
    assert_eq!((p.running, p.max_running), (0, None));
}

#[tokio::test]
async fn a_full_runner_queues_the_next_thread_by_name_without_a_seat() {
    let fx = Fx::with_pool().await;
    fx.seat(
        "claude-seat-01",
        BucketSharing::Personal,
        Some(1),
        5,
        pooling::TOKEN_A,
    )
    .await;
    announce(&fx, "lima", json!({"max_running": 1})).await;
    fx.live("lima").await;

    let first = start_on(&fx, "takes the slot", "lima").await;
    assert_eq!(first.summary.status, ThreadStatus::Provisioning);
    let second = start_on(&fx, "waits", "lima").await;
    assert_eq!(second.summary.status, ThreadStatus::Queued);
    assert_eq!(second.queue_reason, Some(QueueReason::RunnerBusy));
    let named = second.queue_runner.unwrap();
    assert_eq!(named.name, "lima");
    assert_eq!((named.running, named.max_running), (1, Some(1)));
    // The gate comes before the seat: no seat row was written for the waiting thread.
    assert_eq!(pool_leases(&fx, &second.summary.key).await, 0);
    assert_eq!(pool_leases(&fx, &first.summary.key).await, 1);
    // The detail read says the same.
    let got = get(&fx, &second.summary.key).await;
    assert_eq!(got.queue_reason, Some(QueueReason::RunnerBusy));

    // Still full: the dispatcher leaves it queued.
    assert_eq!(
        wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap(),
        0
    );
    // The first thread finishes; the dispatcher admits the second.
    fx.exec(
        "UPDATE threads.pool_lease SET state = 'released' WHERE thread_id = $1",
        &first.summary.key,
    )
    .await;
    free(&fx, &first.summary.key).await;
    assert_eq!(
        wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap(),
        1
    );
    let got = get(&fx, &second.summary.key).await;
    assert_ne!(got.summary.status, ThreadStatus::Queued);
    assert_eq!(got.queue_runner, None);
}

#[tokio::test]
async fn an_offline_runner_queues_the_thread_without_a_seat() {
    let fx = Fx::with_pool().await;
    fx.seat(
        "claude-seat-01",
        BucketSharing::Personal,
        Some(1),
        5,
        pooling::TOKEN_A,
    )
    .await;
    announce(&fx, "lima", json!({"max_running": 4})).await;
    let renewed = plus(fx.now(), -600);
    fx.lease_times("lima", renewed, plus(renewed, 90)).await;

    let t = start_on(&fx, "nobody is home", "lima").await;
    assert_eq!(t.summary.status, ThreadStatus::Queued);
    assert_eq!(t.queue_reason, Some(QueueReason::RunnerOffline));
    let named = t.queue_runner.unwrap();
    assert_eq!(named.name, "lima");
    assert_eq!(named.last_seen, Some(renewed));
    assert_eq!(pool_leases(&fx, &t.summary.key).await, 0);

    // Never connected: offline too, with no last seen.
    announce(&fx, "kyoto", json!({})).await;
    let t = start_on(&fx, "never polled", "kyoto").await;
    assert_eq!(t.queue_reason, Some(QueueReason::RunnerOffline));
    assert_eq!(t.queue_runner.unwrap().last_seen, None);
}

#[tokio::test]
async fn a_thread_queued_on_a_full_runner_does_not_block_one_on_another() {
    let fx = Fx::new().await;
    announce(&fx, "small", json!({"max_running": 1})).await;
    announce(&fx, "big", json!({})).await;
    fx.live("small").await;
    let first = start_on(&fx, "fills small", "small").await;
    let blocked = start_on(&fx, "waits for small", "small").await;
    assert_eq!(blocked.queue_reason, Some(QueueReason::RunnerBusy));
    // `big` is offline when the later thread arrives, so it queues behind the blocked one.
    let later = start_on(&fx, "wants big", "big").await;
    assert_eq!(later.queue_reason, Some(QueueReason::RunnerOffline));
    fx.live("big").await;

    assert_eq!(
        wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap(),
        1
    );
    assert_eq!(
        get(&fx, &blocked.summary.key).await.summary.status,
        ThreadStatus::Queued
    );
    assert_ne!(
        get(&fx, &later.summary.key).await.summary.status,
        ThreadStatus::Queued
    );
    assert_ne!(
        get(&fx, &first.summary.key).await.summary.status,
        ThreadStatus::Queued
    );
}

#[tokio::test]
async fn an_unannounced_cap_admits() {
    let fx = Fx::new().await;
    announce(&fx, "open", json!({"docker_in_thread": "unprivileged"})).await;
    fx.live("open").await;
    for n in 0..3 {
        let t = start_on(&fx, &format!("thread {n}"), "open").await;
        assert_eq!(t.summary.status, ThreadStatus::Provisioning);
    }
}

#[tokio::test]
async fn a_pinned_resume_on_a_disabled_expired_runner_is_offline_and_takes_no_seat() {
    let fx = Fx::new().await;
    announce(&fx, "lima", json!({})).await;
    fx.live("lima").await;
    let t = start_on(&fx, "will be suspended", "lima").await;
    free(&fx, &t.summary.key).await;
    sqlx::query("UPDATE threads.runner_profile SET enabled = false WHERE name = 'lima'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.expired("lima", 10).await;

    let resumed = fx
        .service
        .resume(&fx.cx(member(1)), &t.summary.key, None)
        .await
        .unwrap();
    assert_eq!(resumed.summary.status, ThreadStatus::Queued);
    assert_eq!(resumed.queue_reason, Some(QueueReason::RunnerOffline));
    assert_eq!(resumed.queue_runner.unwrap().name, "lima");
    assert_eq!(pool_leases(&fx, &t.summary.key).await, 0);
}

#[tokio::test]
async fn two_hundred_blocked_threads_do_not_hide_a_later_eligible_one() {
    let fx = Fx::new().await;
    announce(&fx, "off", json!({})).await;
    announce(&fx, "later", json!({})).await;
    for n in 0..200 {
        let t = start_on(&fx, &format!("blocked {n}"), "off").await;
        assert_eq!(t.queue_reason, Some(QueueReason::RunnerOffline));
    }
    let eligible = start_on(&fx, "eligible", "later").await;
    assert_eq!(eligible.summary.status, ThreadStatus::Queued);
    fx.live("later").await;

    assert_eq!(
        wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap(),
        1
    );
    assert_ne!(
        get(&fx, &eligible.summary.key).await.summary.status,
        ThreadStatus::Queued
    );
}
