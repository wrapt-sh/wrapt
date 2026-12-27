//! OS4d, the core side (ADR-0117 section 4): the `host` kind, the server-file gate, the member
//! count on commands, the audit of a thread start (prohibition 7) and what the profile view says.

use serde_json::json;
use wrapt_threads::runner::{NewProfile, create_profile, set_profile_enabled, validate};
use wrapt_threads::sandbox;
use wrapt_threads_api::internal::{
    CommandsQuery, CommandsResponse, InternalErrorCode, RunnerAnnounce, StateReport, Transition,
};
use wrapt_threads_api::{AllowedFor, SandboxState, ThreadsError, host_prohibitions};

use super::support::*;

fn host(name: &str) -> NewProfile {
    NewProfile {
        name: name.to_owned(),
        kind: "host".to_owned(),
        config: json!({"root": "/srv/wp-host"}),
        secret_refs: json!({}),
        capabilities: json!({"docker_in_thread": "none", "isolation": "process"}),
        backend_identity: Some("host:laptop.example".to_owned()),
        allowed_for: AllowedFor::default(),
        enabled: true,
        by: None,
    }
}

/// The deps of a server whose configuration file enables `[runners.host]`.
fn enabled(fx: &Fx) -> wrapt_threads::ThreadsDeps {
    let mut deps = fx.deps.clone();
    deps.host_runner_enabled = true;
    deps
}

/// One human member: the instance of a person who runs Wrapt on a laptop.
async fn single_member(fx: &Fx) {
    sqlx::query(
        "UPDATE identity.\"user\" SET status = 'suspended' WHERE id <> $1 AND NOT is_system",
    )
    .bind(user(1).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
}

fn announce_body() -> RunnerAnnounce {
    RunnerAnnounce {
        kind: "host".to_owned(),
        capabilities: json!({"docker_in_thread": "none", "isolation": "process"}),
        backend_identity: "host:laptop.example".to_owned(),
    }
}

fn poll(runner: &str) -> CommandsQuery {
    CommandsQuery {
        runner: Some(runner.to_owned()),
        owner: Some("o1".to_owned()),
        ..CommandsQuery::default()
    }
}

async fn start_on(fx: &Fx, goal: &str, runner: &str) -> String {
    fx.service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": goal, "runner": runner})),
        )
        .await
        .unwrap()
        .summary
        .key
}

fn sb(key: &str) -> String {
    format!("th-{}", number_of(key))
}

fn ready(generation: u64, epoch: u64, user: Option<&str>) -> StateReport {
    StateReport {
        generation,
        transition: Transition::Attach,
        attempt: 1,
        state: SandboxState::Ready,
        machine: None,
        workspace_ref: Some("ws-example".into()),
        snapshot_ref: None,
        dirty: None,
        error: None,
        unsupported: None,
        epoch: Some(epoch),
        runner_user: user.map(str::to_owned),
    }
}

async fn feed(fx: &Fx, runner: &str) -> CommandsResponse {
    sandbox::commands_as(&fx.deps, &poll(runner), "plane")
        .await
        .unwrap()
        .expect("a command")
}

async fn audit_rows(fx: &Fx) -> Vec<serde_json::Value> {
    sqlx::query_scalar(
        "SELECT details FROM audit.entry WHERE action = 'threads.runner_thread_started'
         ORDER BY occurred_at",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

/// A single-member instance with an enabled host profile `hostp` and one thread on it.
async fn host_thread(fx: &Fx) -> String {
    single_member(fx).await;
    create_profile(&enabled(fx), &host("hostp")).await.unwrap();
    // The control plane `plane` polls both profiles.
    fx.live_as("hostp", "plane", Some("o1")).await;
    fx.live_as("default", "plane", Some("o1")).await;
    start_on(fx, "on the host", "hostp").await
}

#[tokio::test]
async fn a_host_profile_is_refused_unless_the_server_file_enables_it() {
    let fx = Fx::new().await;
    // Off by default: creating, and announcing, are refused with the typed reason.
    let err = create_profile(&fx.deps, &host("hostp")).await.unwrap_err();
    assert_eq!(err, ThreadsError::HostRunnerDisabled);
    assert_eq!(err.reason(), Some("host_runner_disabled"));
    let err = wrapt_threads::runner::announce(&fx.deps, "hostp", &announce_body())
        .await
        .unwrap_err();
    assert_eq!(err.code, InternalErrorCode::InvalidRequest);
    assert!(
        err.detail
            .as_deref()
            .unwrap_or("")
            .contains("host_runner_disabled"),
        "{err:?}"
    );
    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM threads.runner_profile WHERE name = 'hostp'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(rows, 0);

    // On in the file: the profile is created and announced.
    let on = enabled(&fx);
    let v = create_profile(&on, &host("hostp")).await.unwrap();
    assert_eq!(v.kind, "host");
    let v = wrapt_threads::runner::announce(&on, "hostp", &announce_body())
        .await
        .unwrap();
    assert_eq!(v.kind, "host");

    // Enabling is refused again when the file stops enabling it.
    set_profile_enabled(&on, "hostp", false, None)
        .await
        .unwrap();
    let err = set_profile_enabled(&fx.deps, "hostp", true, Some(user(1).as_uuid()))
        .await
        .unwrap_err();
    assert_eq!(err, ThreadsError::HostRunnerDisabled);
    // Disabling is never refused.
    set_profile_enabled(&fx.deps, "hostp", false, None)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_host_profile_is_shared_and_needs_the_acknowledgement_on_a_multi_person_instance() {
    let fx = Fx::new().await;
    let on = enabled(&fx);
    // Nine members: created disabled whatever the draft asks, and shared whatever it declares.
    let v = create_profile(&on, &host("hostp")).await.unwrap();
    assert_eq!(v.cross_thread, "shared");
    assert!(!v.enabled);
    assert_eq!(
        set_profile_enabled(&on, "hostp", true, None)
            .await
            .unwrap_err(),
        ThreadsError::AcknowledgementRequired
    );
    let v = set_profile_enabled(&on, "hostp", true, Some(user(1).as_uuid()))
        .await
        .unwrap();
    assert!(v.enabled);

    // One member: enabled at once.
    let fx = Fx::new().await;
    single_member(&fx).await;
    let v = create_profile(&enabled(&fx), &host("hostp")).await.unwrap();
    assert!(v.enabled && v.cross_thread == "shared");
}

#[test]
fn a_host_profile_takes_a_root_and_a_toolchain_and_nothing_else() {
    let ok = |config: serde_json::Value| validate::validate("host", &config, &json!({}), true);
    assert!(ok(json!({})).is_ok());
    assert!(ok(json!({"root": "/srv/wp-host", "toolchain_dir": "/opt/wp-tc"})).is_ok());
    // No `enabled`: the server's file decides. No credentials, no common container settings.
    for key in [
        "enabled",
        "agent_user",
        "max_running",
        "zone",
        "token",
        "password",
    ] {
        assert!(ok(json!({ key: "x" })).is_err(), "{key}");
    }
    assert!(validate::validate("host", &json!({}), &json!({"host": "env:X"}), true).is_err());
}

#[tokio::test]
async fn the_commands_of_a_host_runner_carry_the_member_count_and_no_other_runner_does() {
    let fx = Fx::new().await;
    let key = host_thread(&fx).await;
    let plain = fx.start("on the default runner").await.summary.key;

    let r = feed(&fx, "hostp").await;
    let c = r.commands.iter().find(|c| c.sandbox == sb(&key)).unwrap();
    assert_eq!(c.instance_members, Some(1));
    let r = feed(&fx, "default").await;
    let c = r.commands.iter().find(|c| c.sandbox == sb(&plain)).unwrap();
    assert_eq!(c.instance_members, None);

    // The single-sandbox read (the reconciler's) carries it too.
    let one = sandbox::sandbox_command(&fx.deps, &sb(&key)).await.unwrap();
    assert_eq!(one.instance_members, Some(1));

    // A second person joins: the count follows (the runner then refuses unless listed).
    sqlx::query("UPDATE identity.\"user\" SET status = 'active' WHERE id = $1")
        .bind(user(2).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let one = sandbox::sandbox_command(&fx.deps, &sb(&key)).await.unwrap();
    assert_eq!(one.instance_members, Some(2));
}

#[tokio::test]
async fn the_first_ready_of_a_host_sandbox_audits_the_start_once() {
    let fx = Fx::new().await;
    let key = host_thread(&fx).await;
    let r = feed(&fx, "hostp").await;
    let epoch = r.epochs["hostp"];
    let c = r.commands.iter().find(|c| c.sandbox == sb(&key)).unwrap();
    let generation = c.generation;

    sandbox::report_state(
        &fx.deps,
        &sb(&key),
        &ready(generation, epoch, Some("wp-agent")),
    )
    .await
    .unwrap();
    let rows = audit_rows(&fx).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["runner"], "hostp");
    assert_eq!(rows[0]["thread"], key);
    assert_eq!(rows[0]["os_user"], "wp-agent");
    let category: String = sqlx::query_scalar(
        "SELECT category FROM audit.entry WHERE action = 'threads.runner_thread_started'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(category, "security");

    // The same report again, and a later attempt of the same start: no second row.
    sandbox::report_state(
        &fx.deps,
        &sb(&key),
        &ready(generation, epoch, Some("wp-agent")),
    )
    .await
    .unwrap();
    let mut later = ready(generation, epoch, Some("wp-agent"));
    later.attempt = 2;
    sandbox::report_state(&fx.deps, &sb(&key), &later)
        .await
        .unwrap();
    assert_eq!(audit_rows(&fx).await.len(), 1);
}

#[tokio::test]
async fn a_host_ready_without_an_os_user_does_not_converge() {
    let fx = Fx::new().await;
    let key = host_thread(&fx).await;
    let r = feed(&fx, "hostp").await;
    let epoch = r.epochs["hostp"];
    let generation = r
        .commands
        .iter()
        .find(|c| c.sandbox == sb(&key))
        .unwrap()
        .generation;

    for user in [None, Some(""), Some("   ")] {
        let err = sandbox::report_state(&fx.deps, &sb(&key), &ready(generation, epoch, user))
            .await
            .unwrap_err();
        assert_eq!(err.code, InternalErrorCode::InvalidRequest, "{user:?}");
    }
    // Nothing was recorded: the sandbox still differs from its desired state, so the control
    // plane keeps getting the command; no audit row exists.
    let state: String = sqlx::query_scalar(
        "SELECT s.state FROM threads.sandbox s JOIN threads.thread t ON t.id = s.thread_id
         WHERE t.number = $1",
    )
    .bind(number_of(&key))
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_ne!(state, "ready");
    assert!(audit_rows(&fx).await.is_empty());
    assert!(
        feed(&fx, "hostp")
            .await
            .commands
            .iter()
            .any(|c| c.sandbox == sb(&key))
    );

    // With the user it converges.
    sandbox::report_state(
        &fx.deps,
        &sb(&key),
        &ready(generation, epoch, Some("wp-agent")),
    )
    .await
    .unwrap();
    assert_eq!(audit_rows(&fx).await.len(), 1);
}

#[tokio::test]
async fn other_runners_ignore_the_runner_user() {
    // A docker sandbox converges as before, and a stray user writes no audit.
    let fx = Fx::new().await;
    fx.live_as("default", "plane", Some("o1")).await;
    let key = fx.start("plain").await.summary.key;
    let r = feed(&fx, "default").await;
    let epoch = r.epochs.get("default").copied().unwrap_or(0);
    let c = r.commands.iter().find(|c| c.sandbox == sb(&key)).unwrap();
    // Even a stray user on a docker sandbox is not an audit event.
    let report = ready(c.generation, epoch, Some("stray"));
    sandbox::report_state(&fx.deps, &sb(&key), &report)
        .await
        .unwrap();
    assert!(audit_rows(&fx).await.is_empty());
}

#[test]
fn the_view_lists_seven_enforced_prohibitions() {
    let list = host_prohibitions();
    assert_eq!(list.len(), 7);
    assert_eq!(
        list.iter().map(|p| p.n).collect::<Vec<_>>(),
        [1, 2, 3, 4, 5, 6, 7]
    );
    assert!(
        list.iter()
            .all(|p| p.status == "enforced" && !p.title.is_empty())
    );
}
