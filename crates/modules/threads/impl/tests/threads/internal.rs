//! The internal sandbox API (plan AG6a D4, G6): long-polled commands, fenced state, step,
//! repo-config, seat, write-back, limit and driver-command calls, and the release barrier.
//! Route-level tests (the control-plane guard, HTTP routing) are in `crates/apps/app/tests`.

use std::time::{Duration, Instant};

use serde_json::json;
use sqlx::Row;
use wrapt_threads::sandbox::{self, InternalError};
use wrapt_threads_api::internal::{
    CommandsQuery, CredentialsQuery, DriverCommandAck, DriverCommandBody, DriverCommandsQuery,
    InternalErrorCode, LimitReport, LimitSignal, MachineInfo, RepoConfig, RepoConfigEntry,
    ReportError, ReportErrorClass, SeatQuery, SeatSecret, StateReport, StepItem, StepReport,
    Transition, WriteBack,
};
use wrapt_threads_api::{
    BucketSharing, CommandOutcome, CredentialId, FinishThread, RequestHandover,
    SandboxDesiredState, SandboxState, StepState, ThreadStatus,
};

use super::support::harness::acme;
use super::support::log;
use super::support::pooling::{TOKEN_A, TOKEN_B, TOKEN_C};
use super::support::*;

fn report(
    generation: u64,
    transition: Transition,
    attempt: u64,
    state: SandboxState,
) -> StateReport {
    StateReport {
        epoch: None,
        runner_user: None,
        generation,
        transition,
        attempt,
        state,
        machine: None,
        workspace_ref: None,
        snapshot_ref: None,
        dirty: None,
        error: None,
        unsupported: None,
    }
}

fn failure(class: ReportErrorClass, retryable: bool) -> StateReport {
    let mut r = report(1, Transition::Claim, 1, SandboxState::Failed);
    r.error = Some(ReportError {
        class,
        retryable,
        detail: "the machine did not boot".to_owned(),
    });
    r
}

fn code(e: &InternalError) -> InternalErrorCode {
    e.code
}

async fn status_of(fx: &Fx, key: &str) -> String {
    sqlx::query_scalar("SELECT status FROM threads.thread WHERE number = $1")
        .bind(number_of(key))
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn sandbox_row(fx: &Fx, key: &str) -> (String, String, i64) {
    sqlx::query_as(
        "SELECT s.state, s.desired_state, s.generation FROM threads.sandbox s
         JOIN threads.thread t ON t.id = s.thread_id WHERE t.number = $1",
    )
    .bind(number_of(key))
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

async fn live_grants(fx: &Fx) -> usize {
    let mut live = 0;
    for n in 1..=9 {
        if let Ok(g) = fx
            .deps
            .identity
            .agent_grants()
            .latest_for_sandbox(&fx.system_cx(), &format!("th-{n}"))
            .await
            && g.revoked_at.is_none()
        {
            live += 1;
        }
    }
    live
}

#[tokio::test]
async fn commands_list_the_sandboxes_whose_desired_state_differs() {
    let fx = Fx::new().await;
    fx.start("first").await;
    let got = sandbox::commands(&fx.deps, &CommandsQuery::default())
        .await
        .unwrap()
        .expect("a start is pending");
    assert_eq!(got.commands.len(), 1);
    let c = &got.commands[0];
    assert_eq!((c.sandbox.as_str(), c.thread.as_str()), ("th-1", "TH-1"));
    assert_eq!(c.generation, 1);
    assert_eq!(c.desired, SandboxDesiredState::Running);
    assert_eq!(c.state, SandboxState::Pending);
    let binding = c.binding.as_ref().expect("a start carries the binding");
    assert_eq!(binding.thread, "TH-1");
    assert_eq!(binding.generation, 1);

    // Reported ready: nothing differs any more.
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(1, Transition::Attach, 1, SandboxState::Ready),
    )
    .await
    .unwrap();
    assert!(
        sandbox::commands(&fx.deps, &CommandsQuery::default())
            .await
            .unwrap()
            .is_none()
    );

    // Suspending changes the desired state: it differs again, without a binding.
    fx.service
        .suspend(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
    let got = sandbox::commands(&fx.deps, &CommandsQuery::default())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.commands[0].desired, SandboxDesiredState::Suspended);
    assert_eq!(got.commands[0].generation, 2);
    assert!(got.commands[0].binding.is_none());
    // A poll that names the cursor it already has waits for something new instead.
    let q = CommandsQuery {
        runner: None,
        owner: None,
        wait: Some("1s".to_owned()),
        after: Some(got.cursor.clone()),
    };
    let started = Instant::now();
    assert!(sandbox::commands(&fx.deps, &q).await.unwrap().is_none());
    assert!(started.elapsed() >= Duration::from_millis(900));
}

#[tokio::test]
async fn a_sandbox_waits_for_its_grant_before_it_is_told_to_start() {
    let fx = Fx::new().await;
    fx.start("first").await;
    fx.exec(
        "UPDATE threads.sandbox SET grant_state = 'issuing' WHERE thread_id = $1",
        "TH-1",
    )
    .await;
    assert!(
        sandbox::commands(&fx.deps, &CommandsQuery::default())
            .await
            .unwrap()
            .is_none(),
        "the egress tier needs the grant before the agent can start"
    );
    fx.exec(
        "UPDATE threads.sandbox SET grant_state = 'live' WHERE thread_id = $1",
        "TH-1",
    )
    .await;
    assert!(
        sandbox::commands(&fx.deps, &CommandsQuery::default())
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn the_long_poll_wakes_on_a_desired_state_change() {
    let fx = Fx::new().await;
    fx.start("first").await;
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(1, Transition::Attach, 1, SandboxState::Ready),
    )
    .await
    .unwrap();
    let deps = fx.deps.clone();
    let started = Instant::now();
    let poll = tokio::spawn(async move {
        sandbox::commands(
            &deps,
            &CommandsQuery {
                runner: None,
                owner: None,
                wait: Some("20s".to_owned()),
                after: None,
            },
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    fx.service
        .suspend(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
    let got = tokio::time::timeout(Duration::from_secs(6), poll)
        .await
        .expect("woken by NOTIFY, not by the wait running out")
        .unwrap()
        .unwrap()
        .expect("the new desired state");
    assert!(started.elapsed() < Duration::from_secs(6));
    assert_eq!(got.commands[0].desired, SandboxDesiredState::Suspended);
}

#[tokio::test]
async fn state_reports_move_the_thread_status() {
    let fx = Fx::new().await;
    fx.start("first").await;
    let ack = sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(1, Transition::Claim, 1, SandboxState::Claiming),
    )
    .await
    .unwrap();
    assert_eq!(
        (ack.generation, ack.desired, ack.duplicate),
        (1, SandboxDesiredState::Running, false)
    );
    assert_eq!(status_of(&fx, "TH-1").await, "provisioning");

    let mut ready = report(1, Transition::Attach, 1, SandboxState::Ready);
    ready.machine = Some(MachineInfo {
        id: "m-fictional-1".to_owned(),
        address: Some("10.20.0.7".parse().unwrap()),
        image: Some("registry.example/wrapt-thread:stable".to_owned()),
        limits: None,
        zone: Some("zone-a".to_owned()),
        started_at: None,
        wrapt: None,
        capabilities: Vec::new(),
    });
    ready.workspace_ref = Some("vol-fictional-1".to_owned());
    ready.dirty = Some(true);
    sandbox::report_state(&fx.deps, "th-1", &ready)
        .await
        .unwrap();
    assert_eq!(
        status_of(&fx, "TH-1").await,
        "provisioning",
        "ready is progress only"
    );
    let (state, address, workspace, dirty): (String, Option<String>, Option<String>, bool) =
        sqlx::query_as(
            "SELECT state, host(address), workspace_ref, dirty FROM threads.sandbox WHERE id = 'th-1'",
        )
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "ready");
    assert_eq!(address.as_deref(), Some("10.20.0.7"));
    assert_eq!(workspace.as_deref(), Some("vol-fictional-1"));
    assert!(dirty);

    // The agent started (the start_agent step): the thread is idle.
    sandbox::report_steps(
        &fx.deps,
        "th-1",
        &StepReport {
            epoch: None,
            generation: 1,
            steps: vec![StepItem {
                key: "start_agent".to_owned(),
                state: StepState::Done,
                started_at: Some(fx.now()),
                finished_at: Some(fx.now()),
                detail: None,
            }],
        },
    )
    .await
    .unwrap();
    assert_eq!(status_of(&fx, "TH-1").await, "idle");

    // Suspend: the report of the new generation puts the sandbox at rest and frees the machine.
    fx.service
        .suspend(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
    let ack = sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(2, Transition::Detach, 1, SandboxState::SuspendedHot),
    )
    .await
    .unwrap();
    assert_eq!(ack.desired, SandboxDesiredState::Suspended);
    assert_eq!(status_of(&fx, "TH-1").await, "suspended");
    let address: Option<String> =
        sqlx::query_scalar("SELECT host(address) FROM threads.sandbox WHERE id = 'th-1'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(address, None, "a detached machine has no address");
    // The runner terminated the machine before it reported the rest: the next resume claims a new
    // one (a stale record made the resume attach to a machine that is gone).
    let machine: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT machine FROM threads.sandbox WHERE id = 'th-1'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(machine, None, "a suspended sandbox names no machine");
    assert!(
        sandbox::commands(&fx.deps, &CommandsQuery::default())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn fatal_classes_fail_the_thread_and_others_do_not() {
    let fx = Fx::new().await;
    for n in 1..=7 {
        fx.service
            .create(&fx.cx(member(1)), start_input(&format!("work {n}")))
            .await
            .unwrap();
    }
    assert_eq!(live_grants(&fx).await, 7);
    // TH-1..4: the four fatal classes (not retryable).
    for (n, class) in [
        (1, ReportErrorClass::Boot),
        (2, ReportErrorClass::RepoAccess),
        (3, ReportErrorClass::DriverFailed),
        (4, ReportErrorClass::Timeout),
    ] {
        let mut r = failure(class, false);
        r.generation = 1;
        sandbox::report_state(&fx.deps, &format!("th-{n}"), &r)
            .await
            .unwrap();
        assert_eq!(
            status_of(&fx, &format!("TH-{n}")).await,
            "failed",
            "{class:?}"
        );
    }
    let classes: Vec<String> = sqlx::query_scalar(
        "SELECT failure_class FROM threads.thread WHERE status = 'failed' ORDER BY number",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(classes, ["boot", "repo_access", "driver_failed", "timeout"]);
    assert_eq!(fx.events("threads.thread.failed").await.len(), 4);
    // The grants are revoked and the desired state is suspended.
    assert_eq!(live_grants(&fx).await, 3);
    assert_eq!(sandbox_row(&fx, "TH-1").await.1, "suspended");

    // A retryable fatal class is the control plane's to retry: nothing changes.
    sandbox::report_state(&fx.deps, "th-5", &failure(ReportErrorClass::Boot, true))
        .await
        .unwrap();
    assert_eq!(status_of(&fx, "TH-5").await, "provisioning");
    // A transient provider problem changes nothing either.
    sandbox::report_state(
        &fx.deps,
        "th-5",
        &failure(ReportErrorClass::Provider, false),
    )
    .await
    .unwrap();
    assert_eq!(status_of(&fx, "TH-5").await, "provisioning");
    // No capacity: back to the queue, the grant and the seat go back with the slot.
    sandbox::report_state(
        &fx.deps,
        "th-6",
        &failure(ReportErrorClass::Capacity, false),
    )
    .await
    .unwrap();
    assert_eq!(status_of(&fx, "TH-6").await, "queued");
    assert_eq!(live_grants(&fx).await, 2);
    // A machine that vanished under a running thread fails it.
    sandbox::report_state(
        &fx.deps,
        "th-7",
        &report(1, Transition::Terminate, 1, SandboxState::Terminated),
    )
    .await
    .unwrap();
    assert_eq!(status_of(&fx, "TH-7").await, "failed");
    assert_eq!(fx.events("threads.thread.failed").await.len(), 5);
}

#[tokio::test]
async fn a_state_report_is_idempotent_per_generation_transition_and_attempt() {
    let fx = Fx::new().await;
    fx.start("first").await;
    let r = failure(ReportErrorClass::Boot, false);
    let first = sandbox::report_state(&fx.deps, "th-1", &r).await.unwrap();
    assert!(!first.duplicate);
    let again = sandbox::report_state(&fx.deps, "th-1", &r).await.unwrap();
    assert!(again.duplicate);
    assert_eq!(fx.events("threads.thread.failed").await.len(), 1);
    // Admission and the failure: the repeat added none.
    assert_eq!(fx.events("threads.thread.status_changed").await.len(), 2);
    // A new attempt is a new report; the failure already moved the generation on, so it is stale.
    let mut next = r.clone();
    next.attempt = 2;
    let e = sandbox::report_state(&fx.deps, "th-1", &next)
        .await
        .unwrap_err();
    assert_eq!(code(&e), InternalErrorCode::StaleGeneration);
}

#[tokio::test]
async fn a_failed_repo_setup_is_a_warning_not_a_failure() {
    let fx = Fx::new().await;
    fx.start("first").await;
    sandbox::report_steps(
        &fx.deps,
        "th-1",
        &StepReport {
            epoch: None,
            generation: 1,
            steps: vec![StepItem {
                key: "run_repo_setup".to_owned(),
                state: StepState::Failed,
                started_at: Some(fx.now()),
                finished_at: Some(fx.now()),
                detail: Some("exit status 1".to_owned()),
            }],
        },
    )
    .await
    .unwrap();
    assert_eq!(status_of(&fx, "TH-1").await, "provisioning");
    let (kind, origin, payload): (String, String, serde_json::Value) = sqlx::query_as(
        "SELECT e.kind, e.origin, e.payload FROM threads.event e JOIN threads.thread t ON t.id = e.thread_id WHERE t.number = 1",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!((kind.as_str(), origin.as_str()), ("system", "system"));
    assert_eq!(payload["code"], "setup.failed");
    // The agent starts as usual.
    sandbox::report_steps(
        &fx.deps,
        "th-1",
        &StepReport {
            epoch: None,
            generation: 1,
            steps: vec![StepItem {
                key: "start_agent".to_owned(),
                state: StepState::Done,
                started_at: None,
                finished_at: None,
                detail: None,
            }],
        },
    )
    .await
    .unwrap();
    assert_eq!(status_of(&fx, "TH-1").await, "idle");
}

#[tokio::test]
async fn steps_are_stored_with_timings_and_served_in_the_detail() {
    let fx = Fx::new().await;
    fx.start("first").await;
    let started = fx.now();
    fx.advance(12);
    let acked = sandbox::report_steps(
        &fx.deps,
        "th-1",
        &StepReport {
            epoch: None,
            generation: 1,
            steps: vec![
                StepItem {
                    key: "start_vm".to_owned(),
                    state: StepState::Done,
                    started_at: Some(started),
                    finished_at: Some(fx.now()),
                    detail: None,
                },
                StepItem {
                    key: "fetch_repos".to_owned(),
                    state: StepState::Running,
                    started_at: Some(fx.now()),
                    finished_at: None,
                    detail: Some("acme/app".to_owned()),
                },
            ],
        },
    )
    .await
    .unwrap();
    assert_eq!(acked.recorded, 2);
    let t = fx.service.get(&fx.cx(member(1)), "TH-1").await.unwrap();
    let vm = t.steps.iter().find(|s| s.key == "start_vm").unwrap();
    assert_eq!(vm.state, StepState::Done);
    assert_eq!(vm.started_at, Some(started));
    assert_eq!(vm.finished_at.unwrap(), plus(started, 12));
    let fetch = t.steps.iter().find(|s| s.key == "fetch_repos").unwrap();
    assert_eq!(fetch.state, StepState::Running);
    assert_eq!(fetch.detail.as_deref(), Some("acme/app"));
    // Last write wins per key.
    sandbox::report_steps(
        &fx.deps,
        "th-1",
        &StepReport {
            epoch: None,
            generation: 1,
            steps: vec![StepItem {
                key: "fetch_repos".to_owned(),
                state: StepState::Done,
                started_at: Some(fx.now()),
                finished_at: Some(fx.now()),
                detail: None,
            }],
        },
    )
    .await
    .unwrap();
    let t = fx.service.get(&fx.cx(member(1)), "TH-1").await.unwrap();
    assert_eq!(
        t.steps
            .iter()
            .find(|s| s.key == "fetch_repos")
            .unwrap()
            .state,
        StepState::Done
    );
    // The core's own step is not the control plane's to report; unknown keys are refused.
    for key in ["reserve_capacity", "not_a_step"] {
        let e = sandbox::report_steps(
            &fx.deps,
            "th-1",
            &StepReport {
                epoch: None,
                generation: 1,
                steps: vec![StepItem {
                    key: key.to_owned(),
                    state: StepState::Done,
                    started_at: None,
                    finished_at: None,
                    detail: None,
                }],
            },
        )
        .await
        .unwrap_err();
        assert_eq!(code(&e), InternalErrorCode::InvalidRequest, "{key}");
    }
}

#[tokio::test]
async fn an_unknown_sandbox_is_not_found() {
    let fx = Fx::new().await;
    for id in ["th-99", "th-0x1", "TH-1", "x"] {
        let e = sandbox::report_state(
            &fx.deps,
            id,
            &report(1, Transition::Claim, 1, SandboxState::Claiming),
        )
        .await
        .unwrap_err();
        assert_eq!(code(&e), InternalErrorCode::NotFound, "{id}");
    }
    assert_eq!(
        code(&sandbox::binding(&fx.deps, "th-99").await.unwrap_err()),
        InternalErrorCode::NotFound
    );
}

#[tokio::test]
async fn repo_config_stores_egress_entries_and_opt_ins() {
    let fx = Fx::new().await;
    let project = fx
        .pproject("Both", &[("acme/app", "main"), ("acme/docs", "main")])
        .await;
    fx.service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "x", "project": project})),
        )
        .await
        .unwrap();
    let ack = sandbox::repo_config(
        &fx.deps,
        "th-1",
        &RepoConfig {
            generation: 1,
            repos: vec![
                RepoConfigEntry {
                    repo: "acme/app".to_owned(),
                    egress: vec!["registry.example".to_owned(), "*.cdn.example".to_owned()],
                    harness_opt_in: [("acme".to_owned(), true)].into(),
                },
                RepoConfigEntry {
                    repo: "acme/unknown".to_owned(),
                    egress: vec![],
                    harness_opt_in: Default::default(),
                },
            ],
        },
    )
    .await
    .unwrap();
    assert_eq!(ack.updated, 1, "only repos of the thread count");
    let rows: Vec<(String, Vec<String>, serde_json::Value, bool)> = sqlx::query_as(
        "SELECT repo, egress_entries, harness_opt_in, config_reported_at IS NOT NULL FROM threads.thread_repo ORDER BY repo",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            (
                "acme/app".to_owned(),
                vec!["registry.example".to_owned(), "*.cdn.example".to_owned()],
                json!({"acme": true}),
                true
            ),
            ("acme/docs".to_owned(), vec![], json!({}), false),
        ]
    );
    // A replay replaces the entries.
    sandbox::repo_config(
        &fx.deps,
        "th-1",
        &RepoConfig {
            generation: 1,
            repos: vec![RepoConfigEntry {
                repo: "acme/app".to_owned(),
                egress: vec![],
                harness_opt_in: Default::default(),
            }],
        },
    )
    .await
    .unwrap();
    let (entries, opt_in): (Vec<String>, serde_json::Value) = sqlx::query_as(
        "SELECT egress_entries, harness_opt_in FROM threads.thread_repo WHERE repo = 'acme/app'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(entries.is_empty() && opt_in == json!({}));
}

#[tokio::test]
#[allow(deprecated)] // the legacy binding fields stay for threadd until the contract step
async fn the_binding_names_the_thread_and_the_seat_but_holds_no_secret() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat("claude-pool-01", BucketSharing::Pooled, None, 2, TOKEN_A)
        .await;
    let project = fx.pproject("App", &[("acme/app", "main")]).await;
    fx.service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "Fix the login redirect", "project": project})),
        )
        .await
        .unwrap();
    let b = sandbox::binding(&fx.deps, "th-1").await.unwrap();
    assert_eq!(
        (b.schema, b.thread.as_str(), b.sandbox.as_str()),
        (1, "TH-1", "th-1")
    );
    assert_eq!(b.generation, 1);
    assert_eq!(b.owner.handle, "@user1");
    assert_eq!(b.owner.id, user(1).as_uuid());
    assert!(!b.owner.git_email.is_empty());
    assert_eq!(b.repos.len(), 1);
    assert_eq!(b.repos[0].repo, "acme/app");
    assert!(b.context_md.contains("Fix the login redirect"));
    // Legacy fields (plan D4): every installed module, enabled; the open web is always on.
    let sources: Vec<(&str, bool)> = b
        .data_sources
        .iter()
        .map(|s| (s.source.as_str(), s.enabled))
        .collect();
    assert_eq!(
        sources,
        [
            ("notes", true),
            ("boards", true),
            ("campaigns", true),
            ("outreach", true),
            ("tasks", true),
            ("crm", true),
            ("revenue", true)
        ]
    );
    assert!(b.open_web);
    let seat = b.seat.as_ref().expect("the thread holds a lease");
    assert_eq!(seat.fence, 1);
    // No secret anywhere in the document.
    let text = serde_json::to_string(&b).unwrap();
    assert!(!text.contains("fictional-secret"), "{text}");
    assert!(!text.contains(TOKEN_A));
    assert!(!text.to_lowercase().contains("hrn_agt_"));
}

#[tokio::test]
async fn seat_write_back_and_limits_are_fenced_by_generation_and_by_lease_fence() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat("a-pool", BucketSharing::Pooled, None, 2, TOKEN_A)
        .await;
    let b = fx
        .seat("b-pool", BucketSharing::Pooled, None, 2, TOKEN_B)
        .await;
    fx.start("work").await;
    // The seat goes to the holder of fence 1 at generation 1, and only to it.
    let got = sandbox::seat(
        &fx.deps,
        "th-1",
        &SeatQuery {
            generation: 1,
            fence: 1,
        },
    )
    .await
    .unwrap();
    assert_eq!(got.secret.expose(), TOKEN_A);
    let credential: CredentialId = got.credential_id;
    let e = sandbox::seat(
        &fx.deps,
        "th-1",
        &SeatQuery {
            generation: 7,
            fence: 1,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(code(&e), InternalErrorCode::StaleGeneration);
    let e = sandbox::seat(
        &fx.deps,
        "th-1",
        &SeatQuery {
            generation: 1,
            fence: 9,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(code(&e), InternalErrorCode::LeaseMoved);

    // The first bucket hits its limit: the thread rotates to b-pool (fence 2).
    let hit = |fence| LimitReport {
        generation: 1,
        lease_fence: fence,
        signal: LimitSignal::LimitHit,
        resets_at: Some(plus(fx.now(), 7200)),
        five_hour_pct: None,
        weekly_pct: None,
    };
    let ack = sandbox::limits(&fx.deps, "th-1", &hit(1)).await.unwrap();
    assert!(ack.cooling && ack.rotated);
    // Delayed traffic of the old holder is refused and changes nothing.
    let e = sandbox::limits(&fx.deps, "th-1", &hit(1))
        .await
        .unwrap_err();
    assert_eq!(code(&e), InternalErrorCode::LeaseMoved);
    assert_eq!(
        fx.bucket_status(b.id).await,
        "ok",
        "the replacement bucket stays ok"
    );
    // Its lease is releasing: the credential is not delivered again until the scrub is confirmed,
    // and once it is, the fence names no live lease.
    let e = sandbox::seat(
        &fx.deps,
        "th-1",
        &SeatQuery {
            generation: 1,
            fence: 1,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(code(&e), InternalErrorCode::ScrubPending);
    wrapt_threads::pool::confirm_released(&fx.deps, "TH-1")
        .await
        .unwrap();
    let e = sandbox::seat(
        &fx.deps,
        "th-1",
        &SeatQuery {
            generation: 1,
            fence: 1,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(code(&e), InternalErrorCode::LeaseMoved);
    let e = sandbox::write_back(
        &fx.deps,
        credential,
        &WriteBack {
            sandbox: "th-1".to_owned(),
            generation: 1,
            fence: 1,
            content: SeatSecret::new("{\"tokens\":{}}"),
            login_revision: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(code(&e), InternalErrorCode::LeaseMoved);
    // A stale generation on a limit report or a write-back is a different error.
    let mut stale = hit(2);
    stale.generation = 3;
    assert_eq!(
        code(&sandbox::limits(&fx.deps, "th-1", &stale).await.unwrap_err()),
        InternalErrorCode::StaleGeneration
    );
    let e = sandbox::write_back(
        &fx.deps,
        credential,
        &WriteBack {
            sandbox: "th-1".to_owned(),
            generation: 3,
            fence: 2,
            content: SeatSecret::new("x"),
            login_revision: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(code(&e), InternalErrorCode::StaleGeneration);
    // The replacement seat is served.
    let new = sandbox::seat(
        &fx.deps,
        "th-1",
        &SeatQuery {
            generation: 1,
            fence: 2,
        },
    )
    .await
    .unwrap();
    assert_eq!(new.secret.expose(), TOKEN_B);
}

fn ack(generation: u64, outcome: CommandOutcome) -> DriverCommandAck {
    DriverCommandAck {
        generation,
        outcome,
        detail: None,
    }
}

#[tokio::test]
async fn driver_commands_are_delivered_until_acknowledged_and_fenced_by_generation() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat("a-pool", BucketSharing::Pooled, None, 2, TOKEN_A)
        .await;
    fx.seat("b-pool", BucketSharing::Pooled, None, 2, TOKEN_B)
        .await;
    fx.start("work").await;
    // A rotation queues restart_driver for generation 1.
    sandbox::limits(
        &fx.deps,
        "th-1",
        &LimitReport {
            generation: 1,
            lease_fence: 1,
            signal: LimitSignal::LimitHit,
            resets_at: None,
            five_hour_pct: None,
            weekly_pct: None,
        },
    )
    .await
    .unwrap();
    let q = DriverCommandsQuery {
        generation: 1,
        after: 0,
        wait: None,
    };
    let got = sandbox::driver_commands(&fx.deps, "th-1", &q)
        .await
        .unwrap();
    assert_eq!(got.commands.len(), 1);
    assert_eq!((got.commands[0].seq, got.commands[0].generation), (1, 1));
    assert!(matches!(
        got.commands[0].body,
        DriverCommandBody::RestartDriver { .. }
    ));
    // Delivered again until it is acknowledged; `after` skips what the driver has handled.
    assert_eq!(
        sandbox::driver_commands(&fx.deps, "th-1", &q)
            .await
            .unwrap()
            .commands
            .len(),
        1
    );
    let later = DriverCommandsQuery {
        after: 1,
        ..q.clone()
    };
    assert!(
        sandbox::driver_commands(&fx.deps, "th-1", &later)
            .await
            .unwrap()
            .commands
            .is_empty()
    );

    // A stale generation is refused on the poll and on the acknowledgement; nothing changes.
    let stale = DriverCommandsQuery {
        generation: 5,
        ..q.clone()
    };
    assert_eq!(
        code(
            &sandbox::driver_commands(&fx.deps, "th-1", &stale)
                .await
                .unwrap_err()
        ),
        InternalErrorCode::StaleGeneration
    );
    let e = sandbox::ack_driver_command(&fx.deps, "th-1", 1, &ack(5, CommandOutcome::Ok))
        .await
        .unwrap_err();
    assert_eq!(code(&e), InternalErrorCode::StaleGeneration);
    assert_eq!(
        fx.lease_count("releasing").await,
        1,
        "the old lease still waits"
    );

    // The restart's acknowledgement is the barrier for the rotated-away lease.
    sandbox::ack_driver_command(&fx.deps, "th-1", 1, &ack(1, CommandOutcome::Failed))
        .await
        .unwrap();
    assert_eq!(
        fx.lease_count("releasing").await,
        1,
        "a failed restart confirms nothing"
    );
    sandbox::ack_driver_command(&fx.deps, "th-1", 1, &ack(1, CommandOutcome::Ok))
        .await
        .unwrap();
    assert_eq!(fx.lease_count("releasing").await, 0);
    assert_eq!(fx.lease_count("released").await, 1);
    // Idempotent; and an unknown command is not found.
    sandbox::ack_driver_command(&fx.deps, "th-1", 1, &ack(1, CommandOutcome::Ok))
        .await
        .unwrap();
    let e = sandbox::ack_driver_command(&fx.deps, "th-1", 9, &ack(1, CommandOutcome::Ok))
        .await
        .unwrap_err();
    assert_eq!(code(&e), InternalErrorCode::NotFound);
}

#[tokio::test]
async fn a_suspend_and_resume_before_any_report_is_still_handed_to_the_control_plane() {
    let fx = Fx::new().await;
    fx.start("first").await;
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(1, Transition::Attach, 1, SandboxState::Ready),
    )
    .await
    .unwrap();
    assert!(
        sandbox::commands(&fx.deps, &CommandsQuery::default())
            .await
            .unwrap()
            .is_none()
    );
    let cx = fx.cx(member(1));
    fx.service.suspend(&cx, "TH-1", None).await.unwrap();
    // The thread settles as suspended while the sandbox still shows its last report (`ready`).
    fx.exec(
        "UPDATE threads.thread SET status = 'suspended' WHERE id = $1",
        "TH-1",
    )
    .await;
    fx.service.resume(&cx, "TH-1", None).await.unwrap();
    // Not `ready`: the machine was told to stop, and its credentials are to be removed. The
    // control plane ends it and starts a new one. Told "ready", it kept the machine, whose agent
    // never came back, and the thread stayed "resuming".
    let (state, desired, generation) = sandbox_row(&fx, "TH-1").await;
    assert_eq!(
        (state.as_str(), desired.as_str(), generation),
        ("suspending", "running", 3)
    );
    let got = sandbox::commands(&fx.deps, &CommandsQuery::default())
        .await
        .unwrap()
        .expect("the resume of generation 3 is pending");
    assert_eq!(got.commands.len(), 1);
    assert_eq!(got.commands[0].generation, 3);
    assert_eq!(got.commands[0].desired, SandboxDesiredState::Running);
    // Reporting ready for the new generation converges it.
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(3, Transition::Attach, 1, SandboxState::Ready),
    )
    .await
    .unwrap();
    assert!(
        sandbox::commands(&fx.deps, &CommandsQuery::default())
            .await
            .unwrap()
            .is_none()
    );
}

/// Suspended and resumed again before the control plane reported anything about the start: the
/// last report is the end of the suspend before that. It says nothing about the seat the start
/// took, which the new agent would wait for.
#[tokio::test]
async fn a_start_that_is_suspended_and_resumed_at_once_releases_its_seat_first() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat(
        "claude-pool-01",
        wrapt_threads_api::BucketSharing::Pooled,
        None,
        2,
        pooling::TOKEN_A,
    )
    .await;
    fx.start("first").await;
    let releasing = async || {
        let leases = fx.leases_of("TH-1").await;
        leases.iter().filter(|(s, _)| s == "releasing").count()
    };
    let cx = fx.cx(member(1));
    let ready = report(1, Transition::Attach, 1, SandboxState::Ready);
    sandbox::report_state(&fx.deps, "th-1", &ready)
        .await
        .unwrap();
    fx.service.suspend(&cx, "TH-1", None).await.unwrap();
    let suspended = report(2, Transition::Terminate, 1, SandboxState::SuspendedHot);
    sandbox::report_state(&fx.deps, "th-1", &suspended)
        .await
        .unwrap();

    // The suspend has ended: an ordinary resume.
    assert_eq!(releasing().await, 0);
    fx.service.resume(&cx, "TH-1", None).await.unwrap();
    let state = |row: (String, String, i64)| (row.0, row.2);
    assert_eq!(
        state(sandbox_row(&fx, "TH-1").await),
        ("suspended_hot".to_owned(), 3)
    );

    fx.service.suspend(&cx, "TH-1", None).await.unwrap();
    fx.service.resume(&cx, "TH-1", None).await.unwrap();
    assert_eq!(releasing().await, 1);
    assert_eq!(
        state(sandbox_row(&fx, "TH-1").await),
        ("suspending".to_owned(), 5)
    );
    // What the control plane then reports first, without a machine to end.
    let ended = report(5, Transition::Terminate, 1, SandboxState::Resuming);
    sandbox::report_state(&fx.deps, "th-1", &ended)
        .await
        .unwrap();
    assert_eq!(releasing().await, 0);
    assert_eq!(status_of(&fx, "TH-1").await, "resuming");
}

/// A suspend that a resume overtook ends with the machine gone and the sandbox `resuming`. The
/// command must not name the machine any more: a control plane that restarts at that moment would
/// attach the workspace to it instead of claiming a new one.
#[tokio::test]
async fn a_terminated_machine_is_forgotten_also_while_the_thread_resumes() {
    let fx = Fx::new().await;
    fx.start("first").await;
    let cx = fx.cx(member(1));
    let named = |r: StateReport| StateReport {
        machine: Some(
            serde_json::from_value(serde_json::json!({
                "id": "harness-m-old", "address": "192.0.2.7"
            }))
            .unwrap(),
        ),
        workspace_ref: Some("harness-ws-example".to_owned()),
        ..r
    };
    let ready = named(report(1, Transition::Attach, 1, SandboxState::Ready));
    sandbox::report_state(&fx.deps, "th-1", &ready)
        .await
        .unwrap();
    fx.service.suspend(&cx, "TH-1", None).await.unwrap();
    fx.service.resume(&cx, "TH-1", None).await.unwrap();
    let command = async || {
        let all = sandbox::commands(&fx.deps, &CommandsQuery::default()).await;
        all.unwrap().expect("the resume").commands.remove(0)
    };
    assert_eq!(command().await.machine.unwrap().id, "harness-m-old");
    // The detach still names it, and a terminate that failed keeps it.
    let detached = named(report(3, Transition::Detach, 1, SandboxState::Suspending));
    let failed = StateReport {
        error: failure(ReportErrorClass::Provider, true).error,
        ..report(3, Transition::Terminate, 1, SandboxState::Suspending)
    };
    for r in [detached, failed] {
        sandbox::report_state(&fx.deps, "th-1", &r).await.unwrap();
        assert!(command().await.machine.is_some());
    }

    let ended = report(3, Transition::Terminate, 2, SandboxState::Resuming);
    sandbox::report_state(&fx.deps, "th-1", &ended)
        .await
        .unwrap();
    let c = command().await;
    assert!(c.machine.is_none(), "{:?}", c.machine);
    assert_eq!(c.state, SandboxState::Resuming);
    assert_eq!(c.workspace_ref.as_deref(), Some("harness-ws-example"));
    assert_eq!(status_of(&fx, "TH-1").await, "resuming");
}

#[tokio::test]
async fn machine_time_accumulates_from_ready_to_the_next_state_and_ignores_duplicates() {
    let fx = Fx::new().await;
    fx.start("first").await;
    let cx = fx.cx(member(1));
    let usage = |fx: &Fx| {
        let service = fx.service.clone();
        let cx = fx.cx(member(1));
        async move {
            service
                .get(&cx, "TH-1")
                .await
                .unwrap()
                .usage
                .machine_seconds
        }
    };
    assert_eq!(usage(&fx).await, 0);
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(1, Transition::Attach, 1, SandboxState::Ready),
    )
    .await
    .unwrap();
    fx.advance(300);
    assert_eq!(usage(&fx).await, 300, "the open interval counts");
    // A second `ready` of the same generation (the reconciler observing) does not restart it.
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(1, Transition::Observe, 2, SandboxState::Ready),
    )
    .await
    .unwrap();
    fx.advance(300);
    fx.service.suspend(&cx, "TH-1", None).await.unwrap();
    let suspended = report(2, Transition::Detach, 1, SandboxState::SuspendedHot);
    sandbox::report_state(&fx.deps, "th-1", &suspended)
        .await
        .unwrap();
    assert_eq!(usage(&fx).await, 600);
    // A duplicate and a later observation of the suspended machine add nothing, however late.
    sandbox::report_state(&fx.deps, "th-1", &suspended)
        .await
        .unwrap();
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(2, Transition::Observe, 2, SandboxState::SuspendedHot),
    )
    .await
    .unwrap();
    fx.advance(3600);
    assert_eq!(usage(&fx).await, 600, "suspended time is not machine time");
    // Resume, run five more minutes: 15 minutes in all.
    assert_eq!(status_of(&fx, "TH-1").await, "suspended");
    fx.service.resume(&cx, "TH-1", None).await.unwrap();
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(3, Transition::Attach, 1, SandboxState::Ready),
    )
    .await
    .unwrap();
    fx.advance(300);
    assert_eq!(usage(&fx).await, 900);
}

#[tokio::test]
async fn an_old_scrub_acknowledgement_releases_only_its_own_lease() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    for (label, token) in [
        ("a-pool", TOKEN_A),
        ("b-pool", TOKEN_B),
        ("c-pool", TOKEN_C),
    ] {
        fx.seat(label, BucketSharing::Pooled, None, 1, token).await;
    }
    fx.start("work").await;
    let hit = |fence: u64| LimitReport {
        generation: 1,
        lease_fence: fence,
        signal: LimitSignal::LimitHit,
        resets_at: None,
        five_hour_pct: None,
        weekly_pct: None,
    };
    // Rotation A -> B (restart_driver seq 1), then B -> C (seq 2); neither is acknowledged yet.
    sandbox::limits(&fx.deps, "th-1", &hit(1)).await.unwrap();
    // A thread rotates for a limit once in ten minutes (F2-4).
    fx.advance(11 * 60);
    sandbox::limits(&fx.deps, "th-1", &hit(2)).await.unwrap();
    assert_eq!(fx.lease_count("releasing").await, 2);
    // The first acknowledgement frees A only; B keeps its slot until its own scrub is confirmed.
    sandbox::ack_driver_command(&fx.deps, "th-1", 1, &ack(1, CommandOutcome::Ok))
        .await
        .unwrap();
    assert_eq!(
        fx.leases_of("TH-1").await,
        vec![
            ("released".into(), 1),
            ("releasing".into(), 2),
            ("active".into(), 3)
        ]
    );
    // A replay of the first acknowledgement is harmless.
    sandbox::ack_driver_command(&fx.deps, "th-1", 1, &ack(1, CommandOutcome::Ok))
        .await
        .unwrap();
    assert_eq!(fx.lease_count("releasing").await, 1);
    sandbox::ack_driver_command(&fx.deps, "th-1", 2, &ack(1, CommandOutcome::Ok))
        .await
        .unwrap();
    assert_eq!(fx.lease_count("releasing").await, 0);
    assert_eq!(fx.lease_count("released").await, 2);
}

#[tokio::test]
async fn the_driver_command_poll_wakes_when_a_command_is_queued() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat("a-pool", BucketSharing::Pooled, None, 2, TOKEN_A)
        .await;
    fx.seat("b-pool", BucketSharing::Pooled, None, 2, TOKEN_B)
        .await;
    fx.start("work").await;
    let deps = fx.deps.clone();
    let poll = tokio::spawn(async move {
        sandbox::driver_commands(
            &deps,
            "th-1",
            &DriverCommandsQuery {
                generation: 1,
                after: 0,
                wait: Some("20s".to_owned()),
            },
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let started = Instant::now();
    sandbox::limits(
        &fx.deps,
        "th-1",
        &LimitReport {
            generation: 1,
            lease_fence: 1,
            signal: LimitSignal::LimitHit,
            resets_at: None,
            five_hour_pct: None,
            weekly_pct: None,
        },
    )
    .await
    .unwrap();
    let got = tokio::time::timeout(Duration::from_secs(6), poll)
        .await
        .expect("woken by the NOTIFY of the queued command")
        .unwrap()
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(6));
    assert_eq!(got.commands.len(), 1);
}

#[tokio::test]
async fn the_scrub_acknowledgement_frees_the_seat_and_finishes_a_handover() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat("a-pool", BucketSharing::Pooled, None, 2, TOKEN_A)
        .await;
    fx.start("work").await;
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(1, Transition::Attach, 1, SandboxState::Ready),
    )
    .await
    .unwrap();
    sandbox::report_steps(
        &fx.deps,
        "th-1",
        &StepReport {
            epoch: None,
            generation: 1,
            steps: vec![StepItem {
                key: "start_agent".to_owned(),
                state: StepState::Done,
                started_at: None,
                finished_at: None,
                detail: None,
            }],
        },
    )
    .await
    .unwrap();
    // Ann hands the running thread to Ben; Ben accepts.
    fx.service
        .request_handover(&fx.cx(member(1)), "TH-1", RequestHandover { to: user(2) })
        .await
        .unwrap();
    fx.service
        .accept_handover(&fx.cx(member(2)), "TH-1")
        .await
        .unwrap();
    let phase: String = sqlx::query_scalar("SELECT phase FROM threads.thread_handover")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(phase, "scrubbing");
    assert_eq!(fx.lease_count("releasing").await, 1);
    // The driver acknowledges the scrub for the live generation: the barrier opens.
    let pending = sandbox::driver_commands(
        &fx.deps,
        "th-1",
        &DriverCommandsQuery {
            generation: 1,
            after: 0,
            wait: None,
        },
    )
    .await
    .unwrap();
    let scrub = pending
        .commands
        .iter()
        .find(|c| matches!(c.body, DriverCommandBody::ScrubCredentials))
        .expect("a scrub was queued");
    sandbox::ack_driver_command(&fx.deps, "th-1", scrub.seq, &ack(1, CommandOutcome::Ok))
        .await
        .unwrap();
    let phase: String = sqlx::query_scalar("SELECT phase FROM threads.thread_handover")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(phase, "completed");
    let owner: uuid::Uuid = sqlx::query_scalar("SELECT owner_id FROM threads.thread")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(owner, user(2).as_uuid());
    // The new owner's grant is issued and the new seat has a new fence.
    let g = fx
        .deps
        .identity
        .agent_grants()
        .latest_for_sandbox(&fx.system_cx(), "th-1")
        .await
        .unwrap();
    assert_eq!(g.on_behalf_of, user(2));
    assert!(g.revoked_at.is_none());
    let e = sandbox::seat(
        &fx.deps,
        "th-1",
        &SeatQuery {
            generation: 1,
            fence: 1,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(
        code(&e),
        InternalErrorCode::LeaseMoved,
        "the old fence is gone"
    );
    sandbox::seat(
        &fx.deps,
        "th-1",
        &SeatQuery {
            generation: 1,
            fence: 2,
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn detach_and_terminate_reports_release_the_seat() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat("a-pool", BucketSharing::Pooled, None, 1, TOKEN_A)
        .await;
    fx.start("work").await;
    fx.service
        .suspend(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
    assert_eq!(fx.lease_count("releasing").await, 1);
    // No acknowledgement of a scrub ever comes; the control plane's detach report is enough.
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(2, Transition::Detach, 1, SandboxState::SuspendedHot),
    )
    .await
    .unwrap();
    assert_eq!(fx.lease_count("releasing").await, 0);
    assert_eq!(fx.lease_count("released").await, 1);
    // Finish, then terminate: the same barrier.
    fx.service
        .resume(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
    fx.service
        .finish(
            &fx.cx(member(1)),
            "TH-1",
            FinishThread {
                result: None,
                force: true,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(fx.lease_count("releasing").await, 1);
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(4, Transition::Terminate, 1, SandboxState::Terminated),
    )
    .await
    .unwrap();
    assert_eq!(fx.lease_count("releasing").await, 0);
    assert_eq!(status_of(&fx, "TH-1").await, ThreadStatus::Done.as_str());
}

#[tokio::test]
async fn delayed_traffic_is_refused_across_retry_resume_and_stop() {
    let fx = Fx::new().await;
    fx.start("work").await;
    // A fatal failure, then a retry: a new attempt, a new generation.
    sandbox::report_state(&fx.deps, "th-1", &failure(ReportErrorClass::Boot, false))
        .await
        .unwrap();
    let before = sandbox_row(&fx, "TH-1").await;
    fx.service
        .retry(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
    let after = sandbox_row(&fx, "TH-1").await;
    assert!(after.2 > before.2);
    // The old attempt's late report (generation 1) is refused and changes nothing.
    let late = report(1, Transition::Attach, 1, SandboxState::Ready);
    let e = sandbox::report_state(&fx.deps, "th-1", &late)
        .await
        .unwrap_err();
    assert_eq!(code(&e), InternalErrorCode::StaleGeneration);
    assert_eq!(sandbox_row(&fx, "TH-1").await, after);
    // Resume after a suspend: the old suspend's late reports are stale.
    let cx = fx.cx(member(1));
    fx.service.suspend(&cx, "TH-1", None).await.unwrap();
    let suspended_generation = u64::try_from(sandbox_row(&fx, "TH-1").await.2).unwrap();
    fx.service.resume(&cx, "TH-1", None).await.unwrap();
    let late = report(
        suspended_generation,
        Transition::Detach,
        1,
        SandboxState::SuspendedHot,
    );
    let e = sandbox::report_state(&fx.deps, "th-1", &late)
        .await
        .unwrap_err();
    assert_eq!(code(&e), InternalErrorCode::StaleGeneration);
    assert_eq!(status_of(&fx, "TH-1").await, "resuming");
    // A stop bumps the generation as well.
    fx.service.stop(&cx, "TH-1", None).await.unwrap();
    let e = sandbox::repo_config(
        &fx.deps,
        "th-1",
        &RepoConfig {
            generation: suspended_generation + 1,
            repos: vec![],
        },
    )
    .await
    .unwrap_err();
    assert_eq!(code(&e), InternalErrorCode::StaleGeneration);
}

#[tokio::test]
async fn a_step_state_change_refreshes_the_entity_and_a_duplicate_report_does_not() {
    let fx = Fx::new().await;
    fx.start("first").await;
    let report = |state: StepState| StepReport {
        epoch: None,
        generation: 1,
        steps: vec![StepItem {
            key: "fetch_repos".to_owned(),
            state,
            started_at: Some(fx.now()),
            finished_at: None,
            detail: None,
        }],
    };
    let before = fx.events("threads.thread.updated").await.len();
    let v0 = fx
        .service
        .get(&fx.cx(member(1)), "TH-1")
        .await
        .unwrap()
        .summary
        .version;
    sandbox::report_steps(&fx.deps, "th-1", &report(StepState::Running))
        .await
        .unwrap();
    let updates = fx.events("threads.thread.updated").await;
    assert_eq!(
        updates.len(),
        before + 1,
        "one updated event for the change"
    );
    let payload: serde_json::Value = updates.last().unwrap().get("payload");
    assert!(payload["changes"]["steps"].is_object(), "{payload}");
    let v1 = fx
        .service
        .get(&fx.cx(member(1)), "TH-1")
        .await
        .unwrap()
        .summary
        .version;
    assert!(v1 > v0, "the version moves so entity subscribers refetch");
    // The same report again: nothing changed, nothing emitted.
    sandbox::report_steps(&fx.deps, "th-1", &report(StepState::Running))
        .await
        .unwrap();
    assert_eq!(fx.events("threads.thread.updated").await.len(), before + 1);
    let v2 = fx
        .service
        .get(&fx.cx(member(1)), "TH-1")
        .await
        .unwrap()
        .summary
        .version;
    assert_eq!(v2, v1);
    // A new state is a change again.
    sandbox::report_steps(&fx.deps, "th-1", &report(StepState::Done))
        .await
        .unwrap();
    assert_eq!(fx.events("threads.thread.updated").await.len(), before + 2);
}

#[tokio::test]
async fn a_resumed_thread_reaching_ready_posts_one_resumed_card_with_the_seconds() {
    let fx = Fx::new().await;
    fx.start("first").await;
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(1, Transition::Attach, 1, SandboxState::Ready),
    )
    .await
    .unwrap();
    sandbox::report_steps(
        &fx.deps,
        "th-1",
        &StepReport {
            epoch: None,
            generation: 1,
            steps: vec![StepItem {
                key: "start_agent".to_owned(),
                state: StepState::Done,
                started_at: None,
                finished_at: None,
                detail: None,
            }],
        },
    )
    .await
    .unwrap();
    let cards = |fx: &Fx| -> Vec<serde_json::Value> {
        fx.sink
            .outputs()
            .into_iter()
            .map(|o| o.2)
            .filter(|e| e["kind"] == "system" && e["data"]["code"] == "resumed")
            .collect()
    };
    // The first boot is not a resume.
    assert!(cards(&fx).is_empty());
    fx.service
        .suspend(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(2, Transition::Detach, 1, SandboxState::SuspendedHot),
    )
    .await
    .unwrap();
    fx.service
        .resume(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
    assert_eq!(status_of(&fx, "TH-1").await, "resuming");
    fx.advance(7);
    let mut ready = report(3, Transition::Attach, 1, SandboxState::Ready);
    ready.machine = Some(MachineInfo {
        id: "m-fictional-2".to_owned(),
        address: Some("10.20.0.8".parse().unwrap()),
        image: Some("registry.example/wrapt-thread:stable".to_owned()),
        limits: None,
        zone: None,
        started_at: None,
        wrapt: None,
        capabilities: Vec::new(),
    });
    sandbox::report_state(&fx.deps, "th-1", &ready)
        .await
        .unwrap();
    let got = cards(&fx);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0]["data"]["text"], "Resumed in 7 s");
    assert_eq!(got[0]["data"]["seconds"], 7);
    assert_eq!(
        got[0]["data"]["image"],
        "registry.example/wrapt-thread:stable"
    );
    // The same report again is a duplicate: no second card.
    sandbox::report_state(&fx.deps, "th-1", &ready)
        .await
        .unwrap();
    assert_eq!(cards(&fx).len(), 1);
}

#[tokio::test]
async fn the_detail_returns_the_wrapt_section_reported_with_the_machine() {
    let fx = Fx::new().await;
    fx.start("first").await;
    let t = fx.service.get(&fx.cx(member(1)), "TH-1").await.unwrap();
    assert_eq!(t.wrapt, None);
    let mut ready = report(1, Transition::Attach, 1, SandboxState::Ready);
    ready.machine = Some(MachineInfo {
        id: "m-fictional-1".to_owned(),
        address: None,
        image: None,
        limits: None,
        zone: None,
        started_at: None,
        wrapt: Some(wrapt_threads_api::WraptInfo {
            skills: vec!["wrapt-company".to_owned(), "acme".to_owned()],
            tools: vec!["harness".to_owned(), "gh".to_owned()],
        }),
        capabilities: Vec::new(),
    });
    sandbox::report_state(&fx.deps, "th-1", &ready)
        .await
        .unwrap();
    let t = fx.service.get(&fx.cx(member(1)), "TH-1").await.unwrap();
    let wrapt = t.wrapt.expect("harness");
    assert_eq!(wrapt.skills, ["wrapt-company", "acme"]);
    assert_eq!(wrapt.tools, ["harness", "gh"]);
}

#[tokio::test]
async fn a_loop_run_summary_carries_the_loop_as_a_chip() {
    let fx = Fx::new().await;
    fx.start("first").await;
    fx.start("second").await;
    fx.entity("L", 7, "Weekly digest", "org", &[], None).await;
    sqlx::query("UPDATE threads.thread SET loop_run_ref = 'L-7' WHERE number = 1")
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE threads.thread SET loop_run_ref = 'L-99' WHERE number = 2")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let one = fx.service.get(&fx.cx(member(1)), "TH-1").await.unwrap();
    let chip = one.summary.loop_run.expect("chip");
    assert_eq!(chip.reference, "L-7");
    assert_eq!(chip.title.as_deref(), Some("Weekly digest"));
    // A loop the graph does not know shows its ref.
    let two = fx.service.get(&fx.cx(member(1)), "TH-2").await.unwrap();
    let chip = two.summary.loop_run.expect("chip");
    assert_eq!(chip.reference, "L-99");
    assert_eq!(chip.title, None);
}

async fn refs(fx: &Fx) -> (Option<String>, Option<String>) {
    sqlx::query_as("SELECT workspace_ref, snapshot_ref FROM threads.sandbox WHERE id = 'th-1'")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn wants(fx: &Fx) -> bool {
    sandbox::commands(&fx.deps, &CommandsQuery::default())
        .await
        .unwrap()
        .is_some_and(|r| r.commands.iter().any(|c| c.thread == "TH-1"))
}

/// A running thread whose sandbox holds `vol-fictional-1`, then detached at generation 2 with `desired`.
async fn with_workspace(desired: &str) -> Fx {
    let fx = Fx::new().await;
    fx.start("first").await;
    let mut ready = report(1, Transition::Attach, 1, SandboxState::Ready);
    ready.workspace_ref = Some("vol-fictional-1".to_owned());
    sandbox::report_state(&fx.deps, "th-1", &ready)
        .await
        .unwrap();
    sqlx::query("UPDATE threads.sandbox SET desired_state = $1, generation = 2 WHERE id = 'th-1'")
        .bind(desired)
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx
}

#[tokio::test]
async fn cold_snapshots_then_deleting_the_workspace_clears_its_ref_and_converges() {
    let fx = with_workspace("cold").await;
    assert!(wants(&fx).await);
    let mut snap = report(2, Transition::Snapshot, 1, SandboxState::Suspending);
    snap.snapshot_ref = Some("snap-fictional-1".to_owned());
    sandbox::report_state(&fx.deps, "th-1", &snap)
        .await
        .unwrap();
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(2, Transition::DeleteWorkspace, 1, SandboxState::Suspending),
    )
    .await
    .unwrap();
    let mut cold = report(2, Transition::Observe, 1, SandboxState::SuspendedCold);
    cold.snapshot_ref = Some("snap-fictional-1".to_owned());
    sandbox::report_state(&fx.deps, "th-1", &cold)
        .await
        .unwrap();
    assert_eq!(
        refs(&fx).await,
        (None, Some("snap-fictional-1".to_owned())),
        "the volume is gone, the snapshot stays"
    );
    assert!(!wants(&fx).await, "cold is converged");
    assert_eq!(
        sandbox_row(&fx, "TH-1").await.1,
        "cold",
        "a suspended report does not overwrite the requested cold state"
    );
    assert_eq!(sandbox_row(&fx, "TH-1").await.2, 2, "no generation bump");
}

#[tokio::test]
async fn finishing_detaches_snapshots_deletes_the_workspace_and_terminates() {
    let fx = with_workspace("finished").await;
    for (transition, state) in [
        (Transition::Snapshot, SandboxState::Suspending),
        (Transition::DeleteWorkspace, SandboxState::Suspending),
        (Transition::Terminate, SandboxState::Terminated),
    ] {
        let mut r = report(2, transition, 1, state);
        if transition == Transition::Snapshot {
            r.snapshot_ref = Some("snap-fictional-1".to_owned());
        }
        sandbox::report_state(&fx.deps, "th-1", &r).await.unwrap();
    }
    assert_eq!(refs(&fx).await, (None, Some("snap-fictional-1".to_owned())));
    assert!(!wants(&fx).await);
    let (_, desired, generation) = sandbox_row(&fx, "TH-1").await;
    assert_eq!(
        (desired.as_str(), generation),
        ("finished", 2),
        "a terminated report keeps the finished desired state and the generation"
    );
}

#[tokio::test]
async fn purging_clears_both_refs_and_leaves_the_commands() {
    let fx = with_workspace("purged").await;
    let mut snap = report(2, Transition::Snapshot, 9, SandboxState::Suspending);
    snap.snapshot_ref = Some("snap-fictional-1".to_owned());
    sandbox::report_state(&fx.deps, "th-1", &snap)
        .await
        .unwrap();
    assert!(wants(&fx).await);
    for (transition, state) in [
        (Transition::DeleteWorkspace, SandboxState::Suspending),
        (Transition::DeleteSnapshot, SandboxState::Suspending),
        (Transition::Terminate, SandboxState::Terminated),
    ] {
        sandbox::report_state(&fx.deps, "th-1", &report(2, transition, 1, state))
            .await
            .unwrap();
    }
    assert_eq!(refs(&fx).await, (None, None));
    assert!(!wants(&fx).await, "a purged sandbox leaves the commands");
    let (_, desired, generation) = sandbox_row(&fx, "TH-1").await;
    assert_eq!((desired.as_str(), generation), ("purged", 2));
}

#[tokio::test]
async fn a_repeated_suspended_report_keeps_the_generation() {
    let fx = with_workspace("suspended").await;
    for _ in 0..2 {
        sandbox::report_state(
            &fx.deps,
            "th-1",
            &report(2, Transition::Observe, 1, SandboxState::SuspendedHot),
        )
        .await
        .unwrap();
    }
    let (_, desired, generation) = sandbox_row(&fx, "TH-1").await;
    assert_eq!((desired.as_str(), generation), ("suspended", 2));
    // The next report of the same generation is not stale.
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(2, Transition::Observe, 1, SandboxState::SuspendedHot),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn an_unrequested_suspend_while_running_sets_desired_suspended_once() {
    let fx = Fx::new().await;
    fx.start("first").await;
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(1, Transition::Attach, 1, SandboxState::Ready),
    )
    .await
    .unwrap();
    let before = sandbox_row(&fx, "TH-1").await.2;
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(
            before.cast_unsigned(),
            Transition::Observe,
            1,
            SandboxState::SuspendedHot,
        ),
    )
    .await
    .unwrap();
    let (_, desired, generation) = sandbox_row(&fx, "TH-1").await;
    assert_eq!(desired, "suspended");
    assert_eq!(generation, before + 1, "one bump");
}

#[tokio::test]
async fn a_failed_delete_clears_nothing() {
    let fx = with_workspace("purged").await;
    let mut snap = report(2, Transition::Snapshot, 9, SandboxState::Suspending);
    snap.snapshot_ref = Some("snap-fictional-1".to_owned());
    sandbox::report_state(&fx.deps, "th-1", &snap)
        .await
        .unwrap();
    for transition in [Transition::DeleteWorkspace, Transition::DeleteSnapshot] {
        let mut r = report(2, transition, 1, SandboxState::Suspending);
        r.error = Some(ReportError {
            class: ReportErrorClass::Provider,
            retryable: true,
            detail: "the provider is unavailable".to_owned(),
        });
        sandbox::report_state(&fx.deps, "th-1", &r).await.unwrap();
    }
    assert_eq!(
        refs(&fx).await,
        (
            Some("vol-fictional-1".to_owned()),
            Some("snap-fictional-1".to_owned())
        )
    );
    assert!(wants(&fx).await);
}

#[tokio::test]
async fn one_sandbox_is_answered_even_when_converged_and_an_unknown_one_is_not_found() {
    let fx = Fx::new().await;
    fx.start("first").await;
    let mut ready = report(1, Transition::Attach, 1, SandboxState::Ready);
    ready.workspace_ref = Some("vol-fictional-1".to_owned());
    ready.machine = Some(MachineInfo {
        id: "m-fictional-1".to_owned(),
        address: Some("10.20.0.7".parse().unwrap()),
        image: None,
        limits: None,
        zone: None,
        started_at: None,
        wrapt: None,
        capabilities: Vec::new(),
    });
    sandbox::report_state(&fx.deps, "th-1", &ready)
        .await
        .unwrap();
    // Converged (running and ready): not in the pending commands, but answered by id.
    assert!(!wants(&fx).await);
    let one = sandbox::sandbox_command(&fx.deps, "th-1").await.unwrap();
    assert_eq!(one.thread, "TH-1");
    assert_eq!(one.sandbox, "th-1");
    assert_eq!(one.generation, 1);
    assert_eq!(one.desired, SandboxDesiredState::Running);
    assert_eq!(one.state, SandboxState::Ready);
    assert_eq!(one.workspace_ref.as_deref(), Some("vol-fictional-1"));
    assert_eq!(
        one.machine.as_ref().map(|m| m.id.as_str()),
        Some("m-fictional-1")
    );
    assert!(one.binding.is_none());
    for unknown in ["th-99", "nonsense"] {
        let err = sandbox::sandbox_command(&fx.deps, unknown)
            .await
            .unwrap_err();
        assert_eq!(code(&err), InternalErrorCode::NotFound);
    }
}

// ---- GET /sandbox/{id}/credentials ----------------------------------------------------------

const ACME_SECRET: &str = "fictional-acme-secret-0042";

async fn generation_of(fx: &Fx) -> u64 {
    u64::try_from(sandbox_row(fx, "TH-1").await.2).unwrap()
}

#[tokio::test]
async fn credentials_carry_the_agent_token_of_the_live_grant_and_a_refresh_time() {
    let fx = Fx::new().await;
    fx.service
        .create(&fx.cx(member(1)), input(json!({"goal": "first"})))
        .await
        .unwrap();
    let grant = fx
        .deps
        .identity
        .agent_grants()
        .latest_for_sandbox(&fx.system_cx(), "th-1")
        .await
        .unwrap();
    let got = sandbox::credentials(&fx.deps, "th-1", &CredentialsQuery { generation: 1 })
        .await
        .unwrap();
    assert_eq!(got.agent.grant_id, grant.id.to_string());
    assert!(!got.agent.token.expose().is_empty());
    let now = fx.now();
    assert!(got.agent.expires_at > now);
    // Refresh at half the lifetime.
    let life = got.agent.expires_at.as_microsecond() - now.as_microsecond();
    let until = got.agent.refresh_after.as_microsecond() - now.as_microsecond();
    assert!(
        (until - life / 2).abs() < 2_000_000,
        "refresh_after is about half the lifetime (life {life}, until {until})"
    );
    assert!(got.credentials.is_empty(), "no harness declares one");
    // The grant carries the scopes of every installed module (plan D4).
    assert!(grant.scopes.iter().any(|s| s.to_string() == "threads:read"));
    assert!(grant.scopes.iter().any(|s| s.to_string() == "tasks:write"));
    // A second call mints a fresh token for the same grant.
    let again = sandbox::credentials(&fx.deps, "th-1", &CredentialsQuery { generation: 1 })
        .await
        .unwrap();
    assert_eq!(again.agent.grant_id, got.agent.grant_id);
    assert_ne!(again.agent.token.expose(), got.agent.token.expose());
}

#[tokio::test]
async fn credentials_are_fenced_by_generation_and_unknown_sandboxes_are_not_found() {
    let fx = Fx::new().await;
    fx.start("first").await;
    for stale in [0, 2, 99] {
        let err = sandbox::credentials(&fx.deps, "th-1", &CredentialsQuery { generation: stale })
            .await
            .unwrap_err();
        assert_eq!(code(&err), InternalErrorCode::StaleGeneration);
    }
    for unknown in ["th-99", "nonsense"] {
        let err = sandbox::credentials(&fx.deps, unknown, &CredentialsQuery { generation: 1 })
            .await
            .unwrap_err();
        assert_eq!(code(&err), InternalErrorCode::NotFound);
    }
}

#[tokio::test]
async fn credentials_of_a_revoked_or_never_issued_grant_are_gone() {
    let fx = Fx::new().await;
    fx.start("first").await;
    fx.service
        .suspend(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
    let generation = generation_of(&fx).await;
    let err = sandbox::credentials(&fx.deps, "th-1", &CredentialsQuery { generation })
        .await
        .unwrap_err();
    assert_eq!(code(&err), InternalErrorCode::GrantRevoked);
    assert_eq!(code(&err).status(), 410);
    // Frozen agents: no token for a live grant either.
    let fx = Fx::new().await;
    fx.start("first").await;
    fx.deps
        .identity
        .agent_grants()
        .freeze(&fx.admin_cx(), "test")
        .await
        .unwrap();
    let err = sandbox::credentials(&fx.deps, "th-1", &CredentialsQuery { generation: 1 })
        .await
        .unwrap_err();
    assert_eq!(code(&err), InternalErrorCode::GrantRevoked);
}

#[tokio::test]
async fn a_delivery_is_audited_without_any_token_and_no_log_line_has_one() {
    let (logs, _guard) = log::capture();
    let fx = Fx::new().await;
    fx.harness.install(acme("1.0.0", 'a'));
    fx.service
        .create(&fx.cx(member(1)), input(json!({"goal": "x"})))
        .await
        .unwrap();
    sandbox::binding(&fx.deps, "th-1").await.unwrap();
    let keys = FakePersonalKeys::new();
    keys.set(user(1), ACME_SECRET, "https://acme.example");
    let mut deps = fx.deps.clone();
    deps.personal_credentials = keys;
    let got = sandbox::credentials(&deps, "th-1", &CredentialsQuery { generation: 1 })
        .await
        .unwrap();
    assert_eq!(got.credentials.len(), 1);
    let agent = got.agent.token.expose().to_owned();
    let audits: Vec<String> = sqlx::query_scalar("SELECT entry::text FROM audit.entry entry")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    let events: Vec<String> = sqlx::query_scalar("SELECT payload::text FROM events.outbox")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    let all = format!("{audits:?}{events:?}");
    assert!(all.contains("threads.credentials.delivered"), "audited");
    for text in [all, logs.text(), format!("{got:?}")] {
        assert!(!text.contains(&agent), "agent token leaked");
        assert!(!text.contains(ACME_SECRET), "harness credential leaked");
    }
}

#[tokio::test]
async fn provisioned_is_emitted_once_per_generation_with_the_machine_info() {
    let fx = Fx::new().await;
    fx.start("first").await;
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(1, Transition::Claim, 1, SandboxState::Claiming),
    )
    .await
    .unwrap();
    assert!(fx.events("threads.thread.provisioned").await.is_empty());

    let mut ready = report(1, Transition::Attach, 1, SandboxState::Ready);
    ready.machine = Some(MachineInfo {
        id: "m-fictional-1".to_owned(),
        address: Some("10.20.0.7".parse().unwrap()),
        image: Some("registry.example/wrapt-thread:stable".to_owned()),
        limits: None,
        zone: Some("zone-a".to_owned()),
        started_at: None,
        wrapt: None,
        capabilities: Vec::new(),
    });
    sandbox::report_state(&fx.deps, "th-1", &ready)
        .await
        .unwrap();
    let events = fx.events("threads.thread.provisioned").await;
    assert_eq!(events.len(), 1);
    let payload: serde_json::Value = events[0].get("payload");
    assert_eq!(payload["generation"], 1);
    assert_eq!(payload["machine_id"], "m-fictional-1");
    assert_eq!(payload["image"], "registry.example/wrapt-thread:stable");
    assert_eq!(payload["zone"], "zone-a");
    assert!(
        payload.get("address").is_none(),
        "the address stays internal"
    );

    // Another ready report of the same generation (a restarted driver, a late retry) adds none.
    let mut again = ready.clone();
    again.transition = Transition::Observe;
    again.attempt = 2;
    sandbox::report_state(&fx.deps, "th-1", &again)
        .await
        .unwrap();
    assert_eq!(fx.events("threads.thread.provisioned").await.len(), 1);

    // A resume is a new generation with its own machine.
    fx.service
        .suspend(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
    fx.service
        .resume(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
    let generation: i64 =
        sqlx::query_scalar("SELECT generation FROM threads.sandbox WHERE id = 'th-1'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    let mut second = ready.clone();
    second.generation = u64::try_from(generation).unwrap();
    second.machine.as_mut().unwrap().id = "m-fictional-2".to_owned();
    sandbox::report_state(&fx.deps, "th-1", &second)
        .await
        .unwrap();
    let events = fx.events("threads.thread.provisioned").await;
    assert_eq!(events.len(), 2);
    let payload: serde_json::Value = events[1].get("payload");
    assert_eq!(payload["machine_id"], "m-fictional-2");
}
