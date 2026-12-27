//! OV4e group A: the one runner state vocabulary (plan D1): precedence, where it is shown (admin
//! list, queue runner, the thread detail's runner) and the sign-out flag.

use serde_json::{Value, json};
use wrapt_threads::LateThreads;
use wrapt_threads_api::{
    QueueReason, RunnerProfile, RunnerState, ThreadStatus, ThreadsRunnerAdmin,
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

async fn set(fx: &Fx, name: &str, assignments: &str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE threads.runner_profile SET {assignments} WHERE name = $1"
    )))
    .bind(name)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn online_one_second_before_the_ttl_with_two_of_four_running() {
    let fx = Fx::new().await;
    announce(&fx, "lima", json!({"max_running": 4})).await;
    fx.live("lima").await;
    start_on(&fx, "one", "lima").await;
    start_on(&fx, "two", "lima").await;
    let renewed = fx.now();
    fx.lease_times("lima", renewed, plus(renewed, 90)).await;
    fx.advance(89);
    let p = listed(&fx, "lima").await;
    assert_eq!(p.state, Some(RunnerState::Online));
    assert_eq!((p.running, p.max_running), (2, Some(4)));
}

#[tokio::test]
async fn full_when_the_announced_cap_is_reached() {
    let fx = Fx::new().await;
    announce(&fx, "lima", json!({"max_running": 4})).await;
    fx.live("lima").await;
    for n in 0..3 {
        start_on(&fx, &format!("t{n}"), "lima").await;
        assert_eq!(listed(&fx, "lima").await.state, Some(RunnerState::Online));
    }
    start_on(&fx, "fourth", "lima").await;
    assert_eq!(listed(&fx, "lima").await.state, Some(RunnerState::Full));
    // No announced cap is never full.
    announce(&fx, "open", json!({})).await;
    fx.live("open").await;
    for n in 0..3 {
        start_on(&fx, &format!("o{n}"), "open").await;
    }
    assert_eq!(listed(&fx, "open").await.state, Some(RunnerState::Online));
}

#[tokio::test]
async fn offline_keeps_the_last_renewal_and_never_seen_has_none() {
    let fx = Fx::new().await;
    announce(&fx, "lima", json!({})).await;
    assert_eq!(
        listed(&fx, "lima").await.state,
        Some(RunnerState::NeverSeen)
    );
    let renewed = fx.now();
    fx.lease_times("lima", renewed, plus(renewed, 90)).await;
    fx.advance(90);
    let p = listed(&fx, "lima").await;
    assert_eq!(p.state, Some(RunnerState::Offline));
    assert_eq!(p.last_seen, Some(renewed));
}

#[tokio::test]
async fn the_precedence_is_retired_disabled_draining_then_the_lease() {
    let fx = Fx::new().await;
    announce(&fx, "lima", json!({})).await;
    // Draining beats a missing lease.
    set(&fx, "lima", "draining_since = now()").await;
    let p = listed(&fx, "lima").await;
    assert_eq!(p.state, Some(RunnerState::Draining));
    assert!(p.draining_since.is_some());
    // Draining beats an expired lease too.
    fx.expired("lima", 10).await;
    assert_eq!(listed(&fx, "lima").await.state, Some(RunnerState::Draining));
    // Disabled beats draining.
    set(&fx, "lima", "enabled = false").await;
    assert_eq!(listed(&fx, "lima").await.state, Some(RunnerState::Disabled));
    // Retired beats everything.
    set(&fx, "lima", "retired_at = now()").await;
    let p = listed(&fx, "lima").await;
    assert_eq!(p.state, Some(RunnerState::Retired));
    assert!(p.retired_at.is_some());
    // Retired and enabled and live is still retired.
    set(&fx, "lima", "enabled = true, draining_since = NULL").await;
    fx.live("lima").await;
    assert_eq!(listed(&fx, "lima").await.state, Some(RunnerState::Retired));
}

#[tokio::test]
async fn a_retired_profile_with_accounts_not_signed_out_says_so() {
    let fx = Fx::new().await;
    announce(&fx, "lima", json!({})).await;
    assert!(!listed(&fx, "lima").await.signout_pending);
    set(&fx, "lima", "retired_at = now()").await;
    // Retired, nothing to sign out.
    assert!(!listed(&fx, "lima").await.signout_pending);
    set(&fx, "lima", "retired_accounts = ARRAY['svc-lima']").await;
    assert!(listed(&fx, "lima").await.signout_pending);
    set(&fx, "lima", "accounts_signed_out_at = now()").await;
    assert!(!listed(&fx, "lima").await.signout_pending);
}

#[tokio::test]
async fn the_waiting_thread_and_the_detail_carry_the_state() {
    let fx = Fx::new().await;
    announce(&fx, "lima", json!({"max_running": 1})).await;
    fx.live("lima").await;
    let first = start_on(&fx, "takes lima", "lima").await;
    // The detail's runner: state, last seen, running and the cap.
    let runner = first.runner.unwrap();
    assert_eq!(runner.state, Some(RunnerState::Full));
    assert_eq!((runner.running, runner.max_running), (Some(1), Some(1)));
    assert!(runner.last_seen.is_some());

    let second = start_on(&fx, "waits", "lima").await;
    assert_eq!(second.summary.status, ThreadStatus::Queued);
    assert_eq!(second.queue_reason, Some(QueueReason::RunnerBusy));
    assert_eq!(second.queue_runner.unwrap().state, Some(RunnerState::Full));

    // A pinned thread on a runner that went offline shows it.
    fx.expired("lima", 10).await;
    let got = fx
        .service
        .get(&fx.cx(member(1)), &first.summary.key)
        .await
        .unwrap();
    assert_eq!(got.runner.unwrap().state, Some(RunnerState::Offline));
}

#[tokio::test]
async fn the_state_is_additive_on_the_wire() {
    let fx = Fx::new().await;
    announce(&fx, "lima", json!({})).await;
    let v = serde_json::to_value(listed(&fx, "lima").await).unwrap();
    assert_eq!(v["state"], json!("never_seen"));
    assert!(v.get("draining_since").is_none());
    assert!(v.get("retired_at").is_none());
    assert_eq!(v["signout_pending"], json!(false));
    // Older documents (no state fields) still parse.
    let mut old = v.clone();
    for key in ["state", "signout_pending"] {
        old.as_object_mut().unwrap().remove(key);
    }
    let back: RunnerProfile = serde_json::from_value(old).unwrap();
    assert_eq!(back.state, None);
}
