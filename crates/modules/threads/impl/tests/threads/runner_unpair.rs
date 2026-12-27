//! OV4e group B: unpairing (retiring) a runner (plan D8): who may, what it refuses, the retire
//! transaction and its locks, the sign-out of the control-plane accounts and its retry, what a
//! retired profile refuses at once, and the poll of a controller that serves several runners.

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_threads::LateThreads;
use wrapt_threads::runner::{NewProfile, create_profile};
use wrapt_threads::sandbox::{self, router_as};
use wrapt_threads_api::internal::CommandsQuery;
use wrapt_threads_api::{
    AllowedFor, EnableRunner, QueueReason, RunnerPatch, RunnerProfile, RunnerState,
    SetDefaultRunner, SetProjectDefaultRunner, SetRunnerSecret, ThreadStatus, ThreadsError,
    ThreadsRunnerAdmin,
};

use super::support::*;

fn admin_service(fx: &Fx) -> std::sync::Arc<dyn ThreadsRunnerAdmin> {
    let late = LateThreads::new();
    late.set(fx.deps.clone());
    late.runner_admin().unwrap()
}

fn profile(name: &str) -> NewProfile {
    NewProfile {
        name: name.to_owned(),
        kind: "k8s".to_owned(),
        config: json!({"namespace": name}),
        secret_refs: json!({"kubeconfig": "store:kube"}),
        capabilities: json!({"docker_in_thread": "unprivileged"}),
        backend_identity: Some(format!("k8s:test/{name}")),
        allowed_for: AllowedFor::default(),
        enabled: true,
        by: None,
    }
}

async fn create(fx: &Fx, name: &str) {
    create_profile(&fx.deps, &profile(name)).await.unwrap();
    fx.secrets.put(name, "kube", "fictional-kubeconfig-value");
}

/// One request as the account `who`: the status and the body text.
async fn call(fx: &Fx, who: &str, method: &str, uri: &str, body: Option<Value>) -> (u16, String) {
    let app = router_as(fx.deps.clone(), who, Uuid::now_v7());
    let b = Request::builder().method(method).uri(uri);
    let req = match body {
        Some(v) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&v).unwrap())),
        None => b.body(Body::empty()),
    }
    .unwrap();
    let res = tower::ServiceExt::oneshot(app, req).await.unwrap();
    let status = res.status().as_u16();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn announce(fx: &Fx, who: &str, name: &str) -> (u16, String) {
    call(
        fx,
        who,
        "POST",
        &format!("/sandbox/runners/{name}:announce"),
        Some(
            json!({"kind": "k8s", "capabilities": {"docker_in_thread": "unprivileged"},
                    "backend_identity": format!("k8s:test/{name}")}),
        ),
    )
    .await
}

async fn poll(fx: &Fx, who: &str, runners: &str, owner: &str) -> u16 {
    match call(
        fx,
        who,
        "GET",
        &format!("/sandbox/commands?runner={runners}&owner={owner}"),
        None,
    )
    .await
    .0
    {
        204 => 200,
        other => other,
    }
}

async fn secret(fx: &Fx, who: &str, name: &str) -> (u16, String) {
    call(
        fx,
        who,
        "GET",
        &format!("/sandbox/runners/{name}/secrets/kube?owner=o1"),
        None,
    )
    .await
}

async fn bound(fx: &Fx, profile: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT account FROM threads.runner_binding WHERE profile = $1 ORDER BY account",
    )
    .bind(profile)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

/// A live service account named `name`, as Identity holds it. Returns its id.
async fn account(fx: &Fx, name: &str) -> Uuid {
    fx.deps
        .identity
        .service_accounts()
        .create(
            &fx.system_cx(),
            wrapt_identity::CreateServiceAccount {
                name: name.to_owned(),
                scopes: vec!["sandbox:admin".parse().unwrap()],
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .id
}

async fn live_tokens(fx: &Fx, id: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM identity.service_account_token
         WHERE account_id = $1 AND revoked_at IS NULL",
    )
    .bind(id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

async fn unpair(fx: &Fx, name: &str) -> Result<RunnerProfile, ThreadsError> {
    admin_service(fx).unpair_runner(&fx.admin_cx(), name).await
}

fn agent_cx(fx: &Fx) -> Ctx {
    let (actor, principal) = agent(1);
    Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap()
}

/// A thread pinned to `runner` and suspended (nothing runs on the runner).
async fn suspended_thread_on(fx: &Fx, runner: &str) -> String {
    fx.live(runner).await;
    let key = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "kept workspace", "runner": runner})),
        )
        .await
        .unwrap()
        .summary
        .key;
    fx.report_sandbox(&key, "suspended_hot").await;
    fx.exec(
        "UPDATE threads.thread SET status = 'suspended' WHERE id = $1",
        &key,
    )
    .await;
    key
}

async fn audit_details(fx: &Fx, action: &str) -> Vec<Value> {
    sqlx::query_scalar("SELECT details FROM audit.entry WHERE action = $1 ORDER BY occurred_at")
        .bind(action)
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn unpairing_an_idle_runner_retires_it() {
    let fx = Fx::new().await;
    create(&fx, "lima").await;
    let plane = account(&fx, "plane-a").await;
    assert_eq!(poll(&fx, "plane-a", "lima", "o1").await, 200);
    assert_eq!(bound(&fx, "lima").await, ["plane-a"]);
    let before: (i64, Timestamp0) =
        sqlx::query_as("SELECT epoch, renewed_at FROM threads.runner_lease WHERE profile = 'lima'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    fx.advance(30);

    let p = unpair(&fx, "lima").await.unwrap();
    assert_eq!(p.state, Some(RunnerState::Retired));
    assert!(!p.enabled);
    assert!(p.retired_at.is_some());
    assert_eq!(p.draining_since, None);
    assert!(!p.signout_pending, "the account was signed out at once");
    assert!(bound(&fx, "lima").await.is_empty());
    let after: (i64, Timestamp0, bool) = sqlx::query_as(
        "SELECT epoch, renewed_at, expires_at <= $1 FROM threads.runner_lease WHERE profile = 'lima'",
    )
    .bind(fx.now())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        after.0,
        before.0 + 1,
        "late reports of the old epoch are dropped"
    );
    assert_eq!(after.1, before.1, "last_seen is kept");
    assert!(after.2, "the lease is expired");
    let accounts: Vec<String> = sqlx::query_scalar(
        "SELECT unnest(retired_accounts) FROM threads.runner_profile WHERE name = 'lima'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(accounts, ["plane-a"]);
    assert_eq!(live_tokens(&fx, plane).await, 0, "tokens revoked");

    // The audit row and the event name accounts, nothing else.
    let rows = audit_details(&fx, "threads.runner_unpaired").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0],
        json!({"runner": "lima", "accounts_to_sign_out": ["plane-a"], "accounts_kept": []})
    );
    let events = fx.events("threads.runner.changed").await;
    assert!(
        events
            .iter()
            .any(|e| sqlx::Row::get::<Value, _>(e, "payload")["action"] == "unpaired")
    );

    // The admin list shows it as retired; a repeat changes nothing and revokes nothing more.
    let again = unpair(&fx, "lima").await.unwrap();
    assert_eq!(again.version, p.version);
    assert_eq!(audit_details(&fx, "threads.runner_unpaired").await.len(), 1);
}

type Timestamp0 = wrapt_core::Timestamp;

#[tokio::test]
async fn a_name_with_no_service_account_counts_as_signed_out() {
    let fx = Fx::new().await;
    fx.no_lease("default").await; // `legacy` must serve nothing else
    create(&fx, "lima").await;
    fx.live("lima").await; // binds the account `legacy`, which Identity does not know
    let p = unpair(&fx, "lima").await.unwrap();
    assert_eq!(p.state, Some(RunnerState::Retired));
    assert!(!p.signout_pending);
    let done: bool = sqlx::query_scalar(
        "SELECT accounts_signed_out_at IS NOT NULL FROM threads.runner_profile WHERE name = 'lima'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(done);
}

#[tokio::test]
async fn an_account_that_serves_another_runner_keeps_its_tokens() {
    let fx = Fx::new().await;
    create(&fx, "a").await;
    create(&fx, "b").await;
    let plane = account(&fx, "plane").await;
    assert_eq!(poll(&fx, "plane", "a,b", "o1").await, 200);
    let p = unpair(&fx, "a").await.unwrap();
    assert_eq!(p.state, Some(RunnerState::Retired));
    assert!(!p.signout_pending);
    assert_eq!(live_tokens(&fx, plane).await, 1, "plane still serves b");
    assert_eq!(bound(&fx, "b").await, ["plane"]);
    assert!(bound(&fx, "a").await.is_empty());
    let rows = audit_details(&fx, "threads.runner_unpaired").await;
    assert_eq!(
        rows[0],
        json!({"runner": "a", "accounts_to_sign_out": [], "accounts_kept": ["plane"]})
    );
    // Unpairing b too: now no other live runner needs the account.
    let p = unpair(&fx, "b").await.unwrap();
    assert!(!p.signout_pending);
    assert_eq!(live_tokens(&fx, plane).await, 0);
}

#[tokio::test]
async fn a_failing_sign_out_leaves_the_runner_retired_and_a_second_unpair_finishes_it() {
    let fx = Fx::new().await;
    create(&fx, "lima").await;
    let plane = account(&fx, "plane-a").await;
    assert_eq!(poll(&fx, "plane-a", "lima", "o1").await, 200);
    // Identity cannot revoke: a genuine failure of the revocation, not a missing account.
    sqlx::query("ALTER TABLE identity.service_account_token RENAME TO service_account_token_x")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let p = unpair(&fx, "lima").await.unwrap();
    assert_eq!(p.state, Some(RunnerState::Retired));
    assert!(p.signout_pending, "the sign-out is pending");
    // Safety does not wait for the revocation: the account is refused at once.
    assert_eq!(announce(&fx, "plane-a", "lima").await.0, 409);
    assert_eq!(poll(&fx, "plane-a", "lima", "o1").await, 200);

    sqlx::query("ALTER TABLE identity.service_account_token_x RENAME TO service_account_token")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(live_tokens(&fx, plane).await, 1);
    let done = unpair(&fx, "lima").await.unwrap();
    assert_eq!(done.state, Some(RunnerState::Retired));
    assert!(!done.signout_pending);
    assert_eq!(live_tokens(&fx, plane).await, 0);
    // Only the sign-out was retried: one retire, one audit row, the same version.
    assert_eq!(done.version, p.version);
    assert_eq!(audit_details(&fx, "threads.runner_unpaired").await.len(), 1);
}

#[tokio::test]
async fn a_retired_runner_refuses_its_control_plane_at_once() {
    let fx = Fx::new().await;
    create(&fx, "lima").await;
    let key = suspended_thread_on(&fx, "lima").await;
    fx.no_lease("lima").await;
    assert_eq!(poll(&fx, "plane-a", "lima", "o1").await, 200);
    let sb = format!("th-{}", number_of(&key));
    assert_eq!(secret(&fx, "plane-a", "lima").await.0, 200);
    unpair(&fx, "lima").await.unwrap();

    for (what, (status, body)) in [
        ("announce", announce(&fx, "plane-a", "lima").await),
        ("secret", secret(&fx, "plane-a", "lima").await),
        (
            "profile read",
            call(&fx, "plane-a", "GET", "/sandbox/runners/lima", None).await,
        ),
    ] {
        assert_eq!(status, 409, "{what}");
        assert!(body.contains("runner_retired"), "{what}: {body}");
    }
    // A sandbox-scoped route is refused whoever asks, the former account included.
    for uri in [
        format!("/sandbox/{sb}"),
        format!("/sandbox/{sb}/binding"),
        format!("/sandbox/{sb}/seat"),
    ] {
        assert_eq!(
            call(&fx, "plane-a", "GET", &uri, None).await.0,
            403,
            "{uri}"
        );
        assert_eq!(
            call(&fx, "plane-b", "GET", &uri, None).await.0,
            403,
            "{uri}"
        );
    }
    // Another account cannot claim it through the unbound-claim path either.
    for (what, status) in [
        ("announce", announce(&fx, "plane-b", "lima").await.0),
        ("secret", secret(&fx, "plane-b", "lima").await.0),
        (
            "profile read",
            call(&fx, "plane-b", "GET", "/sandbox/runners/lima", None)
                .await
                .0,
        ),
    ] {
        assert_eq!(status, 409, "{what}");
    }
    assert_eq!(
        poll(&fx, "plane-b", "lima", "o2").await,
        200,
        "a poll that names it does not fail; it lists it as retired"
    );
    assert!(bound(&fx, "lima").await.is_empty(), "nothing was claimed");
}

#[tokio::test]
async fn a_thread_that_ran_on_a_retired_runner_still_names_it_and_waits_offline() {
    let fx = Fx::new().await;
    create(&fx, "lima").await;
    let key = suspended_thread_on(&fx, "lima").await;
    unpair(&fx, "lima").await.unwrap();
    let got = fx.service.get(&fx.cx(member(1)), &key).await.unwrap();
    let runner = got.runner.unwrap();
    assert_eq!(runner.name, "lima");
    assert_eq!(runner.state, Some(RunnerState::Retired));
    // Resuming waits for a runner that will never come back.
    let resumed = fx
        .service
        .resume(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert_eq!(resumed.summary.status, ThreadStatus::Queued);
    assert_eq!(resumed.queue_reason, Some(QueueReason::RunnerOffline));
    assert_eq!(
        resumed.queue_runner.unwrap().state,
        Some(RunnerState::Retired)
    );
}

#[tokio::test]
async fn a_runner_with_a_running_thread_cannot_be_unpaired() {
    let fx = Fx::new().await;
    create(&fx, "lima").await;
    fx.live("lima").await;
    for n in 1..=2 {
        fx.service
            .create(
                &fx.cx(member(1)),
                input(json!({"goal": format!("t{n}"), "runner": "lima"})),
            )
            .await
            .unwrap();
    }
    let err = unpair(&fx, "lima").await.unwrap_err();
    assert_eq!(err, ThreadsError::RunnerInUse { running: 2 });
    assert_eq!(err.reason(), Some("runner_in_use"));
    assert_eq!(err.to_string(), "Drain it first: 2 threads are running");
    let p = admin_service(&fx)
        .get_runner(&fx.admin_cx(), "lima")
        .await
        .unwrap();
    assert!(p.enabled);
    assert_eq!(p.retired_at, None);
    assert!(
        audit_details(&fx, "threads.runner_unpaired")
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn the_managed_local_runner_cannot_be_unpaired() {
    let fx = Fx::new().await;
    create(&fx, wrapt_threads::runner::local::MANAGED_PROFILE).await;
    let err = unpair(&fx, wrapt_threads::runner::local::MANAGED_PROFILE)
        .await
        .unwrap_err();
    assert_eq!(err, ThreadsError::RunnerManaged);
    assert_eq!(err.reason(), Some("runner_managed"));
}

#[tokio::test]
async fn only_an_admin_with_a_recent_sign_in_unpairs() {
    let fx = Fx::new().await;
    create(&fx, "lima").await;
    let svc = admin_service(&fx);
    assert_eq!(
        svc.unpair_runner(&fx.cx(member(1)), "lima")
            .await
            .unwrap_err(),
        ThreadsError::Forbidden
    );
    assert_eq!(
        svc.unpair_runner(&agent_cx(&fx), "lima").await.unwrap_err(),
        ThreadsError::Forbidden
    );
    assert_eq!(
        svc.unpair_runner(&fx.stale_admin_cx(), "lima")
            .await
            .unwrap_err(),
        ThreadsError::StepUpRequired
    );
    assert_eq!(
        unpair(&fx, "nope").await.unwrap_err(),
        ThreadsError::NotFound
    );
    let p = svc.get_runner(&fx.admin_cx(), "lima").await.unwrap();
    assert_eq!(p.retired_at, None);
}

#[tokio::test]
async fn a_retired_runner_takes_no_change_but_a_secret_delete() {
    let fx = Fx::new().await;
    create(&fx, "lima").await;
    create(&fx, "other").await;
    unpair(&fx, "lima").await.unwrap();
    let svc = admin_service(&fx);
    let cx = fx.admin_cx();
    let refused = [
        svc.enable_runner(&cx, "lima", EnableRunner::default())
            .await
            .map(|_| ()),
        svc.drain_runner(&cx, "lima").await.map(|_| ()),
        svc.update_runner(
            &cx,
            "lima",
            serde_json::from_value::<RunnerPatch>(json!({"config": {"namespace": "x"}})).unwrap(),
            None,
        )
        .await
        .map(|_| ()),
        svc.set_default_runner(
            &cx,
            SetDefaultRunner {
                name: Some("lima".into()),
            },
        )
        .await
        .map(|_| ()),
        svc.set_project_default_runner(
            &cx,
            SetProjectDefaultRunner {
                project: "default".into(),
                name: Some("lima".into()),
            },
        )
        .await
        .map(|_| ()),
        svc.set_runner_secret(
            &cx,
            "lima",
            "kube",
            serde_json::from_value::<SetRunnerSecret>(json!({"value": "fictional"})).unwrap(),
        )
        .await,
    ];
    for result in refused {
        let err = result.unwrap_err();
        assert_eq!(err, ThreadsError::RunnerRetired);
        assert_eq!(err.reason(), Some("runner_retired"));
    }
    // `:disable` is idempotent on a retired runner (it is already off) or refused; it never
    // brings it back.
    let _ = svc.disable_runner(&cx, "lima").await;
    let p = svc.get_runner(&cx, "lima").await.unwrap();
    assert_eq!(p.state, Some(RunnerState::Retired));
    // A secret delete still works.
    svc.delete_runner_secret(&cx, "lima", "kube").await.unwrap();
    // The name stays taken.
    assert!(
        svc.create_runner(
            &cx,
            serde_json::from_value(json!({"name": "lima", "kind": "k8s"})).unwrap()
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn a_poll_naming_a_retired_and_a_live_runner_serves_only_the_live_one() {
    let fx = Fx::new().await;
    create(&fx, "a").await;
    create(&fx, "b").await;
    // A thread on each, suspended, with a command pending on each (cold wanted).
    let ka = suspended_thread_on(&fx, "a").await;
    let kb = suspended_thread_on(&fx, "b").await;
    for k in [&ka, &kb] {
        fx.exec(
            "UPDATE threads.sandbox SET desired_state = 'cold' WHERE thread_id = $1",
            k,
        )
        .await;
    }
    fx.no_lease("a").await;
    fx.no_lease("b").await;
    let q = |runners: &str| CommandsQuery {
        runner: Some(runners.to_owned()),
        owner: Some("o1".to_owned()),
        ..CommandsQuery::default()
    };
    let first = sandbox::commands_as(&fx.deps, &q("a,b"), "plane")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.commands.len(), 2);
    assert!(first.retired.is_empty());
    unpair(&fx, "a").await.unwrap();
    fx.advance(30);
    let renewed_before: wrapt_core::Timestamp =
        sqlx::query_scalar("SELECT renewed_at FROM threads.runner_lease WHERE profile = 'b'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();

    let r = sandbox::commands_as(&fx.deps, &q("a,b"), "plane")
        .await
        .expect("a poll naming a retired profile does not fail")
        .expect("answered at once, not after the wait");
    assert_eq!(r.retired, ["a"]);
    let sandboxes: Vec<&str> = r.commands.iter().map(|c| c.sandbox.as_str()).collect();
    assert_eq!(sandboxes, [format!("th-{}", number_of(&kb))]);
    assert_eq!(r.epochs.keys().collect::<Vec<_>>(), ["b"]);
    let renewed_after: wrapt_core::Timestamp =
        sqlx::query_scalar("SELECT renewed_at FROM threads.runner_lease WHERE profile = 'b'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(renewed_after > renewed_before, "b was renewed");
    let a_expired: bool =
        sqlx::query_scalar("SELECT expires_at <= $1 FROM threads.runner_lease WHERE profile = 'a'")
            .bind(fx.now())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(a_expired, "a was not renewed");

    // Only the retired one: answered at once with nothing but the list.
    let only = sandbox::commands_as(&fx.deps, &q("a"), "plane")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(only.retired, ["a"]);
    assert!(only.commands.is_empty());
}

/// Holds `lock_sql` in an open transaction, starts the unpair, and shows it waits for the lock
/// and then completes once the lock is released.
async fn unpair_waits_for(fx: &Fx, lock_sql: &'static str) {
    let mut held = fx.test.admin().begin().await.unwrap();
    sqlx::query(lock_sql).execute(&mut *held).await.unwrap();
    let svc = admin_service(fx);
    let cx = fx.admin_cx();
    let task = tokio::spawn(async move { svc.unpair_runner(&cx, "lima").await });
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!task.is_finished(), "the unpair must wait for: {lock_sql}");
    held.rollback().await.unwrap();
    let p = tokio::time::timeout(Duration::from_secs(20), task)
        .await
        .expect("the unpair completes once the lock is released")
        .unwrap()
        .unwrap();
    assert_eq!(p.state, Some(RunnerState::Retired));
}

#[tokio::test]
async fn the_unpair_takes_the_admission_lock() {
    let fx = Fx::new().await;
    create(&fx, "lima").await;
    unpair_waits_for(
        &fx,
        "SELECT id FROM threads.capacity_quota WHERE id = 1 FOR UPDATE",
    )
    .await;
}

#[tokio::test]
async fn the_unpair_takes_the_claim_lock_of_the_name() {
    let fx = Fx::new().await;
    create(&fx, "lima").await;
    unpair_waits_for(
        &fx,
        "SELECT pg_advisory_xact_lock(hashtextextended('threads.runner_binding:lima', 0))",
    )
    .await;
}

#[tokio::test]
async fn the_unpair_takes_the_profile_and_lease_rows() {
    let fx = Fx::new().await;
    create(&fx, "lima").await;
    fx.live("lima").await;
    unpair_waits_for(
        &fx,
        "SELECT 1 FROM threads.runner_lease WHERE profile = 'lima' FOR UPDATE",
    )
    .await;
    let fx = Fx::new().await;
    create(&fx, "lima").await;
    unpair_waits_for(
        &fx,
        "SELECT 1 FROM threads.runner_profile WHERE name = 'lima' FOR UPDATE",
    )
    .await;
}

#[tokio::test]
async fn a_thread_admitted_while_the_runner_is_unpaired_is_never_admitted_onto_it() {
    let fx = Fx::with_pool().await;
    fx.seat(
        "claude-seat-01",
        wrapt_threads_api::BucketSharing::Personal,
        Some(1),
        3,
        pooling::TOKEN_A,
    )
    .await;
    create(&fx, "lima").await;
    // Offline when the thread arrives: it queues.
    let t = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "waits", "runner": "lima"})),
        )
        .await
        .unwrap();
    assert_eq!(t.summary.status, ThreadStatus::Queued);
    fx.live("lima").await;

    let deps = fx.deps.clone();
    let dispatch = tokio::spawn(async move { wrapt_threads::pool::jobs::dispatch(&deps).await });
    let svc = admin_service(&fx);
    let cx = fx.admin_cx();
    let unpairing = tokio::spawn(async move { svc.unpair_runner(&cx, "lima").await });
    let admitted = dispatch.await.unwrap().unwrap();
    let unpaired = unpairing.await.unwrap();

    let got = fx
        .service
        .get(&fx.cx(member(1)), &t.summary.key)
        .await
        .unwrap();
    match unpaired {
        Ok(p) => {
            assert_eq!(p.state, Some(RunnerState::Retired));
            assert_eq!(admitted, 0, "unpaired first: nothing admitted onto it");
            assert_eq!(got.summary.status, ThreadStatus::Queued);
        }
        Err(e) => {
            assert!(
                matches!(e, ThreadsError::RunnerInUse { running: 1 }),
                "{e:?}"
            );
            assert_eq!(admitted, 1, "admitted first: the unpair saw it");
            assert_ne!(got.summary.status, ThreadStatus::Queued);
        }
    }
}

#[tokio::test]
async fn a_poll_that_passed_the_retired_check_never_renews_the_lease_of_a_runner_unpaired_under_it()
{
    let fx = Fx::new().await;
    create(&fx, "lima").await;
    let q = CommandsQuery {
        runner: Some("lima".to_owned()),
        owner: Some("o1".to_owned()),
        ..CommandsQuery::default()
    };
    // The first poll binds "plane" to lima and takes the lease.
    sandbox::commands_as(&fx.deps, &q, "plane").await.unwrap();
    assert_eq!(bound(&fx, "lima").await, ["plane"]);
    fx.advance(30);

    // An unpair in flight: it holds the locks the retire takes and has written its changes,
    // but has not committed.
    let mut held = fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('threads.runner_binding:lima', 0))")
        .execute(&mut *held)
        .await
        .unwrap();
    sqlx::query("SELECT 1 FROM threads.runner_lease WHERE profile = 'lima' FOR UPDATE")
        .execute(&mut *held)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE threads.runner_profile SET retired_at = now(), enabled = false WHERE name = 'lima'",
    )
    .execute(&mut *held)
    .await
    .unwrap();
    sqlx::query("DELETE FROM threads.runner_binding WHERE profile = 'lima'")
        .execute(&mut *held)
        .await
        .unwrap();
    let expired = fx.now();
    sqlx::query(
        "UPDATE threads.runner_lease SET expires_at = $1, epoch = epoch + 1 WHERE profile = 'lima'",
    )
    .bind(expired)
    .execute(&mut *held)
    .await
    .unwrap();

    // The poll starts while the unpair is open: it sees the profile bound and not retired.
    let deps = fx.deps.clone();
    let task = tokio::spawn(async move { sandbox::commands_as(&deps, &q, "plane").await });
    tokio::time::sleep(Duration::from_millis(600)).await;
    held.commit().await.unwrap();
    let r = tokio::time::timeout(Duration::from_secs(20), task)
        .await
        .expect("the poll ends once the unpair commits")
        .unwrap()
        .expect("a poll naming a retired profile does not fail")
        .expect("answered at once");
    assert_eq!(r.retired, ["lima"]);
    let still_expired: bool = sqlx::query_scalar(
        "SELECT expires_at <= $1 FROM threads.runner_lease WHERE profile = 'lima'",
    )
    .bind(expired)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(
        still_expired,
        "the poll renewed the lease of a retired runner"
    );
}
