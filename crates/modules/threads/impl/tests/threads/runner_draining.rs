//! OV4e group A: draining a runner (plan D3 to D6): who may drain, what no new thread may do
//! afterwards, what threads already pinned keep doing, the way back, and step-up on enabling.

use std::time::Duration;

use serde_json::{Value, json};
use wrapt_core::Ctx;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_threads::LateThreads;
use wrapt_threads_api::{
    BucketSharing, EnableRunner, QueueReason, RunnerState, SetDefaultRunner,
    SetProjectDefaultRunner, ThreadStatus, ThreadsError, ThreadsRunnerAdmin,
};

use crate::support::*;

fn admin_service(fx: &Fx) -> std::sync::Arc<dyn ThreadsRunnerAdmin> {
    let late = LateThreads::new();
    late.set(fx.deps.clone());
    late.runner_admin().unwrap()
}

async fn announce(fx: &Fx, name: &str, kind: &str, capabilities: Value) {
    fx.announce_with(name, kind, &format!("{kind}:test/{name}"), capabilities)
        .await;
}

async fn start(
    fx: &Fx,
    goal: &str,
    runner: Option<&str>,
) -> Result<wrapt_threads_api::Thread, ThreadsError> {
    let mut body = json!({"goal": goal});
    if let Some(r) = runner {
        body["runner"] = json!(r);
    }
    fx.service.create(&fx.cx(member(1)), input(body)).await
}

async fn get(fx: &Fx, key: &str) -> wrapt_threads_api::Thread {
    fx.service.get(&fx.cx(member(1)), key).await.unwrap()
}

async fn seat_rows(fx: &Fx, key: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM threads.pool_lease l JOIN threads.thread t ON t.id = l.thread_id
         WHERE t.number = $1",
    )
    .bind(number_of(key))
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

fn agent_cx(fx: &Fx) -> Ctx {
    let (actor, principal) = agent(1);
    Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap()
}

async fn drain(fx: &Fx, name: &str) -> wrapt_threads_api::RunnerProfile {
    admin_service(fx)
        .drain_runner(&fx.admin_cx(), name)
        .await
        .unwrap()
}

#[tokio::test]
async fn an_admin_with_a_recent_sign_in_drains_and_it_is_idempotent() {
    let fx = Fx::new().await;
    announce(&fx, "lima", "k8s", json!({})).await;
    fx.live("lima").await;
    let p = drain(&fx, "lima").await;
    assert_eq!(p.state, Some(RunnerState::Draining));
    assert!(p.enabled, "draining keeps the profile enabled");
    let since = p.draining_since.unwrap();
    fx.advance(60);
    let again = drain(&fx, "lima").await;
    assert_eq!(
        again.draining_since,
        Some(since),
        "a second drain keeps the start"
    );
    assert_eq!(again.version, p.version, "and changes nothing");
    // One audit row and one event for the change, none for the repeat.
    let audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit.entry WHERE action = 'threads.runner_draining'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(audits, 1);
}

#[tokio::test]
async fn members_and_agents_are_refused_and_a_stale_session_needs_step_up() {
    let fx = Fx::new().await;
    announce(&fx, "lima", "k8s", json!({})).await;
    let svc = admin_service(&fx);
    assert_eq!(
        svc.drain_runner(&fx.cx(member(1)), "lima")
            .await
            .unwrap_err(),
        ThreadsError::Forbidden
    );
    assert_eq!(
        svc.drain_runner(&agent_cx(&fx), "lima").await.unwrap_err(),
        ThreadsError::Forbidden
    );
    assert_eq!(
        svc.drain_runner(&fx.stale_admin_cx(), "lima")
            .await
            .unwrap_err(),
        ThreadsError::StepUpRequired
    );
    assert_eq!(
        svc.drain_runner(&fx.admin_cx(), "nope").await.unwrap_err(),
        ThreadsError::NotFound
    );
}

#[tokio::test]
async fn a_disabled_profile_cannot_be_drained_and_a_retired_one_neither() {
    let fx = Fx::new().await;
    announce(&fx, "lima", "k8s", json!({})).await;
    announce(&fx, "old", "k8s", json!({})).await;
    sqlx::query("UPDATE threads.runner_profile SET enabled = false WHERE name = 'lima'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE threads.runner_profile SET enabled = false, retired_at = now() WHERE name = 'old'",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let svc = admin_service(&fx);
    let err = svc.drain_runner(&fx.admin_cx(), "lima").await.unwrap_err();
    assert_eq!(err, ThreadsError::RunnerNotEnabled);
    assert_eq!(err.reason(), Some("runner_not_enabled"));
    let err = svc.drain_runner(&fx.admin_cx(), "old").await.unwrap_err();
    assert_eq!(err, ThreadsError::RunnerRetired);
    assert_eq!(err.reason(), Some("runner_retired"));
}

#[tokio::test]
async fn no_new_thread_may_choose_a_draining_runner() {
    let fx = Fx::new().await;
    announce(&fx, "lima", "k8s", json!({})).await;
    fx.live("lima").await;
    drain(&fx, "lima").await;
    let err = start(&fx, "named", Some("lima")).await.unwrap_err();
    match err {
        ThreadsError::Invalid(fields) => {
            assert_eq!(fields[0].pointer, "/runner");
            assert_eq!(
                fields[0].message,
                "lima is draining and takes no new threads."
            );
        }
        other => panic!("expected 422 /runner, got {other:?}"),
    }
    assert_eq!(fx.thread_count().await, 0);

    // A retired runner is a 409.
    sqlx::query("UPDATE threads.runner_profile SET enabled = false, retired_at = now(), draining_since = NULL WHERE name = 'lima'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        start(&fx, "named", Some("lima")).await.unwrap_err(),
        ThreadsError::RunnerRetired
    );
}

#[tokio::test]
async fn a_default_that_names_a_draining_runner_refuses_new_starts() {
    let fx = Fx::new().await;
    announce(&fx, "lima", "k8s", json!({})).await;
    announce(&fx, "cloud", "k8s", json!({})).await;
    fx.live("lima").await;
    fx.live("cloud").await;
    let svc = admin_service(&fx);
    // The instance default.
    fx.set("threads.default_runner", json!("lima")).await;
    // The project default.
    svc.set_project_default_runner(
        &fx.admin_cx(),
        SetProjectDefaultRunner {
            project: "default".into(),
            name: Some("cloud".into()),
        },
    )
    .await
    .unwrap();
    drain(&fx, "cloud").await;
    // The project default is draining: refused, not silently replaced by the instance default.
    assert_eq!(
        start(&fx, "project", None).await.unwrap_err(),
        ThreadsError::RunnerUnconfigured
    );
    svc.set_project_default_runner(
        &fx.admin_cx(),
        SetProjectDefaultRunner {
            project: "default".into(),
            name: None,
        },
    )
    .await
    .unwrap();
    assert!(start(&fx, "instance", None).await.is_ok());
    drain(&fx, "lima").await;
    assert_eq!(
        start(&fx, "instance", None).await.unwrap_err(),
        ThreadsError::RunnerUnconfigured
    );
}

#[tokio::test]
async fn the_defaults_refuse_a_draining_or_retired_runner() {
    let fx = Fx::new().await;
    announce(&fx, "lima", "k8s", json!({})).await;
    announce(&fx, "old", "k8s", json!({})).await;
    sqlx::query(
        "UPDATE threads.runner_profile SET enabled = false, retired_at = now() WHERE name = 'old'",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    drain(&fx, "lima").await;
    let svc = admin_service(&fx);
    for result in [
        svc.set_default_runner(
            &fx.admin_cx(),
            SetDefaultRunner {
                name: Some("lima".into()),
            },
        )
        .await
        .map(|_| ()),
        svc.set_project_default_runner(
            &fx.admin_cx(),
            SetProjectDefaultRunner {
                project: "default".into(),
                name: Some("lima".into()),
            },
        )
        .await
        .map(|_| ()),
    ] {
        match result.unwrap_err() {
            ThreadsError::Invalid(fields) => {
                assert_eq!(fields[0].pointer, "/name");
                assert_eq!(fields[0].message, "Choose a runner that takes new threads.");
            }
            other => panic!("expected 422 /name, got {other:?}"),
        }
    }
    for result in [
        svc.set_default_runner(
            &fx.admin_cx(),
            SetDefaultRunner {
                name: Some("old".into()),
            },
        )
        .await
        .map(|_| ()),
        svc.set_project_default_runner(
            &fx.admin_cx(),
            SetProjectDefaultRunner {
                project: "default".into(),
                name: Some("old".into()),
            },
        )
        .await
        .map(|_| ()),
    ] {
        assert_eq!(result.unwrap_err(), ThreadsError::RunnerRetired);
    }
}

#[tokio::test]
async fn threads_already_pinned_keep_running_and_resume_there() {
    let fx = Fx::new().await;
    announce(&fx, "lima", "k8s", json!({})).await;
    fx.live("lima").await;
    let t = start(&fx, "pinned", Some("lima")).await.unwrap();
    assert_eq!(t.summary.status, ThreadStatus::Provisioning);
    drain(&fx, "lima").await;
    // Still the same runner, state draining.
    let got = get(&fx, &t.summary.key).await;
    assert_eq!(
        got.runner.as_ref().unwrap().state,
        Some(RunnerState::Draining)
    );
    // Suspend, then resume: admitted on the draining runner.
    fx.report_sandbox(&t.summary.key, "suspended_hot").await;
    fx.exec(
        "UPDATE threads.thread SET status = 'suspended' WHERE id = $1",
        &t.summary.key,
    )
    .await;
    let resumed = fx
        .service
        .resume(&fx.cx(member(1)), &t.summary.key, None)
        .await
        .unwrap();
    assert_ne!(resumed.summary.status, ThreadStatus::Queued);
    assert_eq!(resumed.queue_reason, None);
    let runner: String = sqlx::query_scalar(
        "SELECT s.runner FROM threads.sandbox s JOIN threads.thread t ON t.id = s.thread_id WHERE t.number = $1",
    )
    .bind(number_of(&t.summary.key))
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(runner, "lima");
}

#[tokio::test]
async fn a_queued_thread_not_yet_pinned_waits_unavailable_without_a_seat_until_reopened() {
    let fx = Fx::with_pool().await;
    fx.seat(
        "claude-seat-01",
        BucketSharing::Personal,
        Some(1),
        3,
        pooling::TOKEN_A,
    )
    .await;
    announce(&fx, "lima", "k8s", json!({})).await;
    // Offline when the thread arrives: it queues.
    let t = start(&fx, "waits", Some("lima")).await.unwrap();
    assert_eq!(t.queue_reason, Some(QueueReason::RunnerOffline));
    fx.live("lima").await;
    drain(&fx, "lima").await;

    let got = get(&fx, &t.summary.key).await;
    assert_eq!(got.summary.status, ThreadStatus::Queued);
    assert_eq!(got.queue_reason, Some(QueueReason::RunnerUnavailable));
    assert_eq!(got.queue_runner.as_ref().unwrap().name, "lima");
    assert_eq!(got.queue_runner.unwrap().state, Some(RunnerState::Draining));
    assert_eq!(seat_rows(&fx, &t.summary.key).await, 0);
    // The dispatcher leaves it queued: no error, nothing admitted, still no seat.
    assert_eq!(
        wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap(),
        0
    );
    assert_eq!(seat_rows(&fx, &t.summary.key).await, 0);
    assert_eq!(
        get(&fx, &t.summary.key).await.summary.status,
        ThreadStatus::Queued
    );

    // Enabling (with a recent sign-in) ends the drain; the dispatcher admits it on lima.
    let p = admin_service(&fx)
        .enable_runner(&fx.admin_cx(), "lima", EnableRunner::default())
        .await
        .unwrap();
    assert_eq!(p.state, Some(RunnerState::Online));
    assert_eq!(p.draining_since, None);
    assert_eq!(
        wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap(),
        1
    );
    let got = get(&fx, &t.summary.key).await;
    assert_ne!(got.summary.status, ThreadStatus::Queued);
    assert_eq!(got.runner.unwrap().name, "lima");
}

#[tokio::test]
async fn a_disabled_and_a_retired_runner_make_a_waiting_thread_unavailable_with_their_state() {
    let fx = Fx::new().await;
    announce(&fx, "lima", "k8s", json!({})).await;
    announce(&fx, "old", "k8s", json!({})).await;
    let a = start(&fx, "a", Some("lima")).await.unwrap();
    let b = start(&fx, "b", Some("old")).await.unwrap();
    for t in [&a, &b] {
        assert_eq!(t.queue_reason, Some(QueueReason::RunnerOffline));
    }
    sqlx::query("UPDATE threads.runner_profile SET enabled = false WHERE name = 'lima'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE threads.runner_profile SET enabled = false, retired_at = now() WHERE name = 'old'",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let a = get(&fx, &a.summary.key).await;
    assert_eq!(a.queue_reason, Some(QueueReason::RunnerUnavailable));
    assert_eq!(a.queue_runner.unwrap().state, Some(RunnerState::Disabled));
    let b = get(&fx, &b.summary.key).await;
    assert_eq!(b.queue_reason, Some(QueueReason::RunnerUnavailable));
    assert_eq!(b.queue_runner.unwrap().state, Some(RunnerState::Retired));
}

#[tokio::test]
async fn enabling_needs_a_recent_sign_in_for_every_runner_and_disabling_clears_the_drain() {
    let fx = Fx::new().await;
    // An isolated (k8s) runner: enabling used to need no step-up.
    announce(&fx, "lima", "k8s", json!({})).await;
    fx.live("lima").await;
    let svc = admin_service(&fx);
    svc.disable_runner(&fx.stale_admin_cx(), "lima")
        .await
        .unwrap();
    assert_eq!(
        svc.enable_runner(&fx.stale_admin_cx(), "lima", EnableRunner::default())
            .await
            .unwrap_err(),
        ThreadsError::StepUpRequired
    );
    // Ending a drain is enabling: a stale session cannot do it either.
    svc.enable_runner(&fx.admin_cx(), "lima", EnableRunner::default())
        .await
        .unwrap();
    drain(&fx, "lima").await;
    assert_eq!(
        svc.enable_runner(&fx.stale_admin_cx(), "lima", EnableRunner::default())
            .await
            .unwrap_err(),
        ThreadsError::StepUpRequired
    );
    assert_eq!(
        svc.get_runner(&fx.admin_cx(), "lima").await.unwrap().state,
        Some(RunnerState::Draining)
    );
    // Disabling is the safe direction (no step-up) and clears the drain.
    let p = svc
        .disable_runner(&fx.stale_admin_cx(), "lima")
        .await
        .unwrap();
    assert_eq!(
        (p.state, p.draining_since),
        (Some(RunnerState::Disabled), None)
    );
    // Enabling afterwards: online again, not draining.
    let p = svc
        .enable_runner(&fx.admin_cx(), "lima", EnableRunner::default())
        .await
        .unwrap();
    assert_eq!(
        (p.state, p.draining_since),
        (Some(RunnerState::Online), None)
    );
}

/// Two disabled runners, `lima` and `cloud`, and a default nobody ever chose.
async fn two_runners_and_no_default() -> Fx {
    let fx = Fx::new().await;
    // The second statement is what the settings service needs to write its audit entry.
    sqlx::raw_sql(
        "DELETE FROM threads.runner_profile; \
         GRANT USAGE ON SCHEMA audit TO harness_settings; \
         GRANT INSERT ON audit.entry TO harness_settings",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    for name in ["lima", "cloud"] {
        announce(&fx, name, "k8s", json!({})).await;
        admin_service(&fx)
            .disable_runner(&fx.admin_cx(), name)
            .await
            .unwrap();
    }
    fx
}

async fn default_of(fx: &Fx) -> Option<String> {
    admin_service(fx)
        .list_runners(&fx.admin_cx())
        .await
        .unwrap()
        .instance_default
}

async fn enable(fx: &Fx, name: &str) -> wrapt_threads_api::RunnerProfile {
    admin_service(fx)
        .enable_runner(&fx.admin_cx(), name, EnableRunner::default())
        .await
        .unwrap()
}

/// Threads and loops need a default to run without a choice, and a loop has nobody to ask. The
/// first runner somebody enables becomes it; what an administrator chose, "none" too, stays.
#[tokio::test]
async fn the_first_enabled_runner_becomes_the_default_unless_somebody_chose() {
    let fx = two_runners_and_no_default().await;
    assert_eq!(default_of(&fx).await, None);
    assert!(enable(&fx, "lima").await.is_default);
    assert_eq!(default_of(&fx).await.as_deref(), Some("lima"));
    assert!(!enable(&fx, "cloud").await.is_default, "the second one");
    assert_eq!(default_of(&fx).await.as_deref(), Some("lima"));

    for chosen in ["", "cloud"] {
        let fx = two_runners_and_no_default().await;
        fx.set("threads.default_runner", json!(chosen)).await;
        assert!(!enable(&fx, "lima").await.is_default);
        assert_eq!(
            default_of(&fx).await.unwrap_or_default(),
            chosen,
            "an administrator chose"
        );
    }
}

/// Holds the write of the default open with `sql` until `runners` are being enabled and all wait
/// for it, so each of them has seen that nobody chose yet. Then ends it with `finish`.
async fn enable_while_the_default_is_written(
    fx: &Fx,
    runners: &[&str],
    sql: &str,
    finish: &str,
) -> Vec<wrapt_threads_api::RunnerProfile> {
    let mut held = fx.test.admin().acquire().await.unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("BEGIN; {sql}")))
        .execute(&mut *held)
        .await
        .unwrap();
    let enabling: Vec<_> = runners
        .iter()
        .map(|name| {
            let (svc, cx, name) = (admin_service(fx), fx.admin_cx(), (*name).to_owned());
            tokio::spawn(
                async move { svc.enable_runner(&cx, &name, EnableRunner::default()).await },
            )
        })
        .collect();
    let all_wait = async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity
                 WHERE wait_event_type = 'Lock' AND datname = current_database()
                   AND query LIKE '%settings.value%'",
            )
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
            if usize::try_from(waiting).unwrap() == runners.len() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), all_wait)
        .await
        .expect("every runner waits to write the default");
    sqlx::raw_sql(sqlx::AssertSqlSafe(finish.to_owned()))
        .execute(&mut *held)
        .await
        .unwrap();
    let mut out = Vec::new();
    for task in enabling {
        out.push(task.await.unwrap().expect("the runner is enabled"));
    }
    out
}

const UNTOUCHED: &str = "INSERT INTO settings.value (key, value, version, updated_at)
     VALUES ('threads.default_runner', NULL, 1, now())";

#[tokio::test]
async fn two_runners_enabled_at_once_make_one_of_them_the_default() {
    let fx = two_runners_and_no_default().await;
    let enabled =
        enable_while_the_default_is_written(&fx, &["lima", "cloud"], UNTOUCHED, "ROLLBACK").await;
    assert!(enabled.iter().all(|r| r.enabled));

    // One of them was written, and the other left it alone.
    let written: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit.entry WHERE action = 'threads.runner_default_set'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(written, 1);
    fx.deps.settings.load().await.unwrap();
    let default = default_of(&fx).await.expect("a default");
    assert!(["lima", "cloud"].contains(&default.as_str()), "{default}");
}

#[tokio::test]
async fn a_none_chosen_while_a_runner_is_enabled_stays() {
    let fx = two_runners_and_no_default().await;
    let none = UNTOUCHED.replace("NULL, 1", "'\"\"', 2");
    let enabled = enable_while_the_default_is_written(&fx, &["lima"], &none, "COMMIT").await;
    assert!(enabled[0].enabled);
    assert!(!enabled[0].is_default);
    let stored: Value =
        sqlx::query_scalar("SELECT value FROM settings.value WHERE key = 'threads.default_runner'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(stored, json!(""));
}

#[tokio::test]
async fn a_member_session_principal_without_the_admin_role_cannot_enable() {
    let fx = Fx::new().await;
    announce(&fx, "lima", "k8s", json!({})).await;
    let p = Principal::new(user(2), Role::Member, PrincipalKind::Session).with_auth_time(fx.now());
    assert_eq!(
        admin_service(&fx)
            .enable_runner(&fx.cx(p), "lima", EnableRunner::default())
            .await
            .unwrap_err(),
        ThreadsError::Forbidden
    );
}
