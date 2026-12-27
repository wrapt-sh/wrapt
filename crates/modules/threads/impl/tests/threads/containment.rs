//! Automatic containment (plan D12, G8; ADR-0057 control 14): the two agent-alarm
//! triggers, duplicates contain once. Egress denials are not recorded and do not contain
//! (the VM is a regular dev machine).

use std::sync::Arc;

use serde_json::Value;
use wrapt_core::alarm::{AgentAlarm, AgentAlarmKind};
use wrapt_core::id::GrantId;
use wrapt_threads::LateThreads;

use crate::support::Fx;

async fn status(fx: &Fx) -> String {
    sqlx::query_scalar("SELECT status FROM threads.thread WHERE number = 1")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn grant_revoked(fx: &Fx) -> bool {
    fx.deps
        .identity
        .agent_grants()
        .latest_for_sandbox(&fx.system_cx(), "th-1")
        .await
        .map(|g| g.revoked_at.is_some())
        .unwrap_or(true)
}

async fn cards(fx: &Fx, code: &str) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT payload FROM threads.event WHERE kind = 'system' AND payload->>'code' = $1 ORDER BY seq",
    )
    .bind(code)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

async fn contained_audits(fx: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM audit.entry WHERE action = 'threads.contained'")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

/// Asserts the full containment effect for `trigger` and returns the event payload.
async fn assert_contained(fx: &Fx, trigger: &str) -> Value {
    assert_eq!(status(fx).await, "suspended");
    assert!(grant_revoked(fx).await, "the grant is revoked");
    let desired: String =
        sqlx::query_scalar("SELECT desired_state FROM threads.sandbox WHERE thread_id = (SELECT id FROM threads.thread WHERE number = 1)")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(desired, "suspended");
    assert_eq!(contained_audits(fx).await, 1);
    let events = fx.events("threads.thread.contained").await;
    assert_eq!(events.len(), 1);
    let payload: Value = sqlx::Row::get(&events[0], "payload");
    assert_eq!(payload["trigger"], trigger);
    assert_eq!(payload["owner_id"], fx.deps_user(1));
    assert!(!payload["detail"].as_str().unwrap().is_empty());
    assert!(!payload["title"].as_str().unwrap().is_empty());
    // The administrators are named for the Inbox alert.
    assert_eq!(payload["admins"], serde_json::json!([fx.deps_user(4)]));
    assert_eq!(cards(fx, "containment").await.len(), 1);
    payload
}

async fn live_grant_id(fx: &Fx) -> GrantId {
    fx.deps
        .identity
        .agent_grants()
        .latest_for_sandbox(&fx.system_cx(), "th-1")
        .await
        .unwrap()
        .id
}

/// Waits for the spawned task of the sync alarm to enqueue the job.
async fn wait_for_job(fx: &Fx) {
    for _ in 0..100 {
        let jobs = wrapt_testkit::jobs::jobs_of_kind(&fx.jobs, fx.test.db(), "threads.contain")
            .await
            .unwrap();
        if !jobs.is_empty() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the alarm did not enqueue threads.contain");
}

fn alarm(fx: &Fx) -> Arc<dyn AgentAlarm> {
    let late = LateThreads::new();
    assert!(late.set(fx.deps.clone()));
    late.agent_alarm()
}

#[tokio::test]
async fn trigger_three_token_replay_from_another_sandbox_contains() {
    let fx = Fx::new().await;
    fx.make_admin(4).await;
    fx.start("work").await;
    let grant_id = live_grant_id(&fx).await;
    alarm(&fx).raise(
        &fx.system_cx(),
        AgentAlarmKind::TokenSandboxMismatch {
            grant_id,
            presented_sandbox: Some("th-2".into()),
        },
    );
    wait_for_job(&fx).await;
    fx.drain_jobs().await;
    assert_contained(&fx, "token_replay").await;
}

#[tokio::test]
async fn trigger_four_write_rate_limit_hits_contain() {
    let fx = Fx::new().await;
    fx.make_admin(4).await;
    fx.start("work").await;
    let grant_id = live_grant_id(&fx).await;
    alarm(&fx).raise(
        &fx.system_cx(),
        AgentAlarmKind::WriteRateLimited { grant_id },
    );
    wait_for_job(&fx).await;
    fx.drain_jobs().await;
    assert_contained(&fx, "write_rate_limit").await;
}

#[tokio::test]
async fn an_alarm_for_a_grant_that_is_not_a_thread_is_ignored() {
    let fx = Fx::new().await;
    fx.start("work").await;
    alarm(&fx).raise(
        &fx.system_cx(),
        AgentAlarmKind::WriteRateLimited {
            grant_id: GrantId::new(),
        },
    );
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    fx.drain_jobs().await;
    assert_eq!(contained_audits(&fx).await, 0);
    assert_eq!(status(&fx).await, "provisioning");
}

#[tokio::test]
async fn duplicates_within_five_minutes_contain_once() {
    let fx = Fx::new().await;
    fx.make_admin(4).await;
    fx.start("work").await;
    let grant_id = live_grant_id(&fx).await;
    let raise = |fx: &Fx| {
        alarm(fx).raise(
            &fx.system_cx(),
            AgentAlarmKind::WriteRateLimited { grant_id },
        );
    };
    raise(&fx);
    raise(&fx);
    wait_for_job(&fx).await;
    fx.drain_jobs().await;
    // And once more after the first job has run, still inside the window.
    fx.advance(120);
    raise(&fx);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    fx.drain_jobs().await;
    assert_contained(&fx, "write_rate_limit").await;
    // After the window the same trigger contains again (an operator resumed the thread).
    fx.advance(400);
    raise(&fx);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    fx.drain_jobs().await;
    assert_eq!(contained_audits(&fx).await, 2);
}
