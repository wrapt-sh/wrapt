//! OV4a group C: `allowed_for` on every path (plan D3): create with a default, the shared
//! admission (defaults changed while queued, revoked eligibility, Loop runs, resume) and the
//! handover.

use serde_json::{Value, json};
use wrapt_threads::runner::{NewProfile, create_profile};
use wrapt_threads_api::{
    AllowedFor, AllowedMode, BucketSharing, QueueReason, Thread, ThreadStatus, ThreadsError,
};

use crate::support::*;

fn profile(name: &str, users: &[u128]) -> NewProfile {
    NewProfile {
        name: name.to_owned(),
        kind: "k8s".to_owned(),
        config: json!({"namespace": name}),
        secret_refs: json!({}),
        capabilities: json!({"docker_in_thread": "unprivileged"}),
        backend_identity: Some(format!("k8s:test/{name}")),
        allowed_for: allowed(users),
        enabled: true,
        by: None,
    }
}

fn allowed(users: &[u128]) -> AllowedFor {
    AllowedFor {
        mode: AllowedMode::Listed,
        users: users.iter().map(|n| user(*n).as_uuid()).collect(),
    }
}

/// A profile for the listed people, with a live lease unless `live` is false.
async fn runner(fx: &Fx, name: &str, users: &[u128], live: bool) {
    create_profile(&fx.deps, &profile(name, users))
        .await
        .unwrap();
    if live {
        fx.live(name).await;
    }
}

async fn restrict(fx: &Fx, name: &str, users: &[u128]) {
    sqlx::query("UPDATE threads.runner_profile SET allowed_for = $2 WHERE name = $1")
        .bind(name)
        .bind(serde_json::to_value(allowed(users)).unwrap())
        .execute(fx.test.admin())
        .await
        .unwrap();
}

async fn instance_default(fx: &Fx, name: &str) {
    fx.set("threads.default_runner", Value::from(name)).await;
}

async fn start(fx: &Fx, n: u128, goal: &str) -> Result<Thread, ThreadsError> {
    fx.service
        .create(&fx.cx(member(n)), start_input(goal))
        .await
}

async fn get(fx: &Fx, n: u128, key: &str) -> Thread {
    fx.service.get(&fx.cx(member(n)), key).await.unwrap()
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

async fn dispatch(fx: &Fx) -> usize {
    wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap()
}

async fn seat(fx: &Fx) {
    fx.seat(
        "claude-seat-01",
        BucketSharing::Personal,
        Some(1),
        5,
        pooling::TOKEN_A,
    )
    .await;
}

#[tokio::test]
async fn create_refuses_an_instance_default_the_person_may_not_use() {
    let fx = Fx::new().await;
    runner(&fx, "private", &[2], true).await;
    instance_default(&fx, "private").await;
    assert_eq!(
        start(&fx, 1, "not allowed").await.unwrap_err(),
        ThreadsError::RunnerNotAllowed
    );
    assert!(start(&fx, 2, "allowed").await.is_ok());
}

#[tokio::test]
async fn create_refuses_a_project_default_the_person_may_not_use() {
    let fx = Fx::new().await;
    runner(&fx, "private", &[2], true).await;
    sqlx::query(
        "INSERT INTO threads.project_setting (platform_project_id, default_runner)
         VALUES ($1, 'private')",
    )
    .bind(wrapt_projects_api::DEFAULT_PROJECT_ID)
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        start(&fx, 1, "not allowed").await.unwrap_err(),
        ThreadsError::RunnerNotAllowed
    );
    assert!(start(&fx, 2, "allowed").await.is_ok());
}

#[tokio::test]
async fn a_default_replaced_while_queued_leaves_the_thread_queued_without_a_seat() {
    let fx = Fx::with_pool().await;
    seat(&fx).await;
    // The member may use the first default, which is offline, so the thread queues.
    runner(&fx, "first", &[1], false).await;
    instance_default(&fx, "first").await;
    let t = start(&fx, 1, "waits").await.unwrap();
    assert_eq!(t.summary.status, ThreadStatus::Queued);
    let key = t.summary.key;

    // The default is replaced by a live runner restricted to others.
    runner(&fx, "second", &[2], true).await;
    instance_default(&fx, "second").await;
    assert_eq!(dispatch(&fx).await, 0);
    let got = get(&fx, 1, &key).await;
    assert_eq!(got.summary.status, ThreadStatus::Queued);
    assert_eq!(got.queue_reason, Some(QueueReason::RunnerNotAllowed));
    assert_eq!(got.queue_runner.unwrap().name, "second");
    assert_eq!(pool_leases(&fx, &key).await, 0);

    // Allowed again: admitted.
    restrict(&fx, "second", &[1, 2]).await;
    assert_eq!(dispatch(&fx).await, 1);
    assert_ne!(get(&fx, 1, &key).await.summary.status, ThreadStatus::Queued);
}

#[tokio::test]
async fn eligibility_revoked_while_queued_keeps_the_thread_queued() {
    let fx = Fx::with_pool().await;
    seat(&fx).await;
    runner(&fx, "lima", &[1], false).await;
    let t = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "waits", "runner": "lima"})),
        )
        .await
        .unwrap();
    assert_eq!(t.queue_reason, Some(QueueReason::RunnerOffline));
    let key = t.summary.key;
    restrict(&fx, "lima", &[2]).await;
    fx.live("lima").await;
    assert_eq!(dispatch(&fx).await, 0);
    let got = get(&fx, 1, &key).await;
    assert_eq!(got.queue_reason, Some(QueueReason::RunnerNotAllowed));
    assert_eq!(got.queue_runner.unwrap().name, "lima");
    assert_eq!(pool_leases(&fx, &key).await, 0);
}

#[tokio::test]
async fn a_loop_run_on_a_runner_its_owner_may_not_use_queues_without_a_seat() {
    let fx = Fx::with_pool().await;
    seat(&fx).await;
    runner(&fx, "private", &[2], true).await;
    instance_default(&fx, "private").await;
    let key = super::loop_runs::start(&fx, super::loop_runs::spec(super::loop_runs::RUN)).await;
    assert_eq!(super::loop_runs::status_of(&fx, &key).await, "queued");
    let got = get(&fx, 1, &key).await;
    assert_eq!(got.queue_reason, Some(QueueReason::RunnerNotAllowed));
    assert_eq!(pool_leases(&fx, &key).await, 0);
    assert_eq!(dispatch(&fx).await, 0);
    restrict(&fx, "private", &[1]).await;
    assert_eq!(dispatch(&fx).await, 1);
    assert_ne!(super::loop_runs::status_of(&fx, &key).await, "queued");
}

#[tokio::test]
async fn resuming_a_pinned_thread_after_losing_eligibility_queues_without_a_seat() {
    let fx = Fx::with_pool().await;
    seat(&fx).await;
    runner(&fx, "lima", &[1], true).await;
    let t = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "work", "runner": "lima"})),
        )
        .await
        .unwrap();
    let key = t.summary.key;
    fx.report_sandbox(&key, "suspended_hot").await;
    fx.exec(
        "UPDATE threads.pool_lease SET state = 'released' WHERE thread_id = $1",
        &key,
    )
    .await;
    fx.exec(
        "UPDATE threads.thread SET status = 'suspended' WHERE id = $1",
        &key,
    )
    .await;
    let before = pool_leases(&fx, &key).await;
    restrict(&fx, "lima", &[2]).await;
    let resumed = fx
        .service
        .resume(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert_eq!(resumed.summary.status, ThreadStatus::Queued);
    assert_eq!(resumed.queue_reason, Some(QueueReason::RunnerNotAllowed));
    assert_eq!(resumed.queue_runner.unwrap().name, "lima");
    assert_eq!(pool_leases(&fx, &key).await, before);
}

#[tokio::test]
async fn the_sandbox_is_pinned_to_the_runner_admission_checked() {
    let fx = Fx::new().await;
    runner(&fx, "open", &[1], true).await;
    runner(&fx, "private", &[2], true).await;
    instance_default(&fx, "open").await;
    // The instance default changes after the admission checks and before the sandbox insert.
    let (admin, settings) = (fx.test.admin().clone(), fx.deps.settings.clone());
    *fx.leases.on_acquire.lock().unwrap() = Some(Box::pin(async move {
        sqlx::query("UPDATE settings.value SET value = $1, version = version + 1 WHERE key = 'threads.default_runner'")
            .bind(Value::from("private"))
            .execute(&admin)
            .await
            .unwrap();
        settings.load().await.unwrap();
    }));
    let t = start(&fx, 1, "race").await.unwrap();
    let pinned: String = sqlx::query_scalar(
        "SELECT s.runner FROM threads.sandbox s JOIN threads.thread t ON t.id = s.thread_id
         WHERE t.number = $1",
    )
    .bind(number_of(&t.summary.key))
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(pinned, "open");
}
