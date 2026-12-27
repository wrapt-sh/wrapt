//! The `sandbox` class (AG7 D8): the run hands a coding-agent session to the host, waits for the
//! host's (or the VM agent's) signal and always leaves the host cleaned up.

use serde_json::{Value, json};
use wrapt_core::principal::DataClass;
use wrapt_core::{Clock, Ctx};
use wrapt_identity::GrantTarget;
use wrapt_loops_api::{
    ErrorClass, HostError, LoopDefinition, LoopsError, ReadsDecl, ReportRun, SandboxOutcome,
};
use wrapt_testkit::jobs::jobs_of_kind;

use super::support::runs::{col, number, published, run_now, run_test, status};
use super::support::{Fx, member, sandbox_def};

const RUN: &str = "L-1/run-1";

fn threads(f: &Fx) -> Ctx {
    Ctx::system("threads", f.clock.clone())
}

fn done() -> SandboxOutcome {
    SandboxOutcome {
        succeeded: true,
        summary: Some("Fixed 2 errors.".to_owned()),
        result: Some(json!({"fixed": 2})),
        error_class: None,
        error_message: None,
        usage: Some(json!({"sandbox_seconds": 421, "input_tokens": 1200})),
    }
}

fn failed() -> SandboxOutcome {
    SandboxOutcome {
        succeeded: false,
        summary: None,
        result: None,
        error_class: Some(ErrorClass::ExecutorError),
        error_message: Some("The session crashed.".to_owned()),
        usage: Some(json!({"sandbox_seconds": 12})),
    }
}

async fn stop_jobs(f: &Fx) -> usize {
    jobs_of_kind(&f.jobs, f.test.db(), "loops.stop_host")
        .await
        .unwrap()
        .len()
}

/// A published sandbox loop whose first run is started and waits for the host.
async fn waiting(f: &Fx) -> String {
    let key = published(f, sandbox_def("Triage the errors.")).await;
    run_now(f, &key).await;
    f.drain_now().await;
    key
}

#[tokio::test]
async fn the_run_starts_the_host_once_and_records_the_thread() {
    let f = Fx::new().await;
    let key = waiting(&f).await;
    assert_eq!(status(&f, &key, 1).await, "running");
    assert_eq!(col(&f, &key, 1, "thread_ref").await, "TH-1");
    assert_eq!(f.host.start_calls(), 1);
    let request = f.host.starts.lock().unwrap()[0].clone();
    assert_eq!(request.run_ref, RUN);
    assert_eq!(request.loop_key, "L-1");
    assert_eq!(request.instructions, "Triage the errors.");
    assert_eq!(request.owner, super::support::user(1));
    assert!(request.integrations.is_empty());
    assert_eq!(request.agent, wrapt_loops_api::LoopAgent::Claude);
    assert!(
        request
            .allowed_tools
            .iter()
            .any(|t| t.contains("report_run"))
    );
    assert_eq!(number(&key), 1);
}

/// A run reads every class its owner holds (threads-ux-v2 D9): nothing is declared.
fn revenue_def(instructions: &str) -> LoopDefinition {
    sandbox_def(instructions)
}

/// Creates and publishes `def` as an owner whose session holds the revenue class.
async fn published_with_revenue(f: &Fx, def: LoopDefinition) -> String {
    let cx = f.cx(super::support::with_class(member(1), DataClass::Revenue));
    let key = f
        .service
        .create(
            &cx,
            wrapt_loops_api::CreateLoop {
                project: None,
                name: "Fictional loop".to_owned(),
                task_ref: None,
                definition: def,
                keep_unavailable_plugin_tools: false,
            },
        )
        .await
        .unwrap()
        .loop_
        .key;
    f.publish_as(&cx, &key).await.unwrap();
    f.drain().await;
    key
}

async fn run_with_revenue(f: &Fx, key: &str) {
    f.service
        .run(
            &f.cx(super::support::with_class(member(1), DataClass::Revenue)),
            key,
            wrapt_loops_api::RunLoop {
                mode: wrapt_loops_api::RunMode::Normal,
                version: wrapt_loops_api::RunVersion::Current,
            },
        )
        .await
        .unwrap();
}

async fn grant_revenue(f: &Fx) {
    f.deps
        .identity
        .grant_data_class(
            &f.admin_cx(),
            GrantTarget::User(super::support::user(1)),
            DataClass::Revenue,
            "fictional test grant",
            None,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn the_request_carries_every_class_the_owner_holds_and_none_with_internet() {
    let f = Fx::new().await;
    grant_revenue(&f).await;
    let key = published_with_revenue(&f, revenue_def("Read revenue.")).await;
    run_with_revenue(&f, &key).await;
    f.drain_now().await;
    let request = f.host.starts.lock().unwrap()[0].clone();
    assert_eq!(request.data_classes, ["revenue"]);

    // A loop that reaches the open web holds no class (threads-ux-v2 D9).
    let web = LoopDefinition {
        reads: ReadsDecl {
            internet: wrapt_loops_api::InternetDecl {
                search: true,
                fetch: false,
            },
            ..ReadsDecl::default()
        },
        ..sandbox_def("Search the web.")
    };
    let web = published_with_revenue(&f, web).await;
    run_with_revenue(&f, &web).await;
    f.drain_now().await;
    let request = f.host.starts.lock().unwrap()[1].clone();
    assert!(request.data_classes.is_empty());
}

#[tokio::test]
async fn a_class_the_owner_lacks_never_reaches_the_host() {
    let f = Fx::new().await;
    // The owner holds the class for an hour only; the run comes later and starts without it.
    let until = wrapt_core::time::Timestamp::from_jiff(
        f.clock
            .now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(3_600))
            .unwrap(),
    );
    f.deps
        .identity
        .grant_data_class(
            &f.admin_cx(),
            GrantTarget::User(super::support::user(1)),
            DataClass::Revenue,
            "fictional test grant",
            Some(until),
        )
        .await
        .unwrap();
    let key = published_with_revenue(&f, revenue_def("Read revenue.")).await;
    f.clock.advance(jiff::SignedDuration::from_secs(2 * 3_600));
    run_with_revenue(&f, &key).await;
    f.drain_now().await;
    assert_eq!(f.host.start_calls(), 1);
    let request = f.host.starts.lock().unwrap()[0].clone();
    assert!(
        request.data_classes.is_empty(),
        "{:?}",
        request.data_classes
    );
}

#[tokio::test]
async fn a_run_that_ends_by_report_run_records_the_hosts_usage() {
    let f = Fx::new().await;
    f.host
        .script_usage(Ok(Some(json!({"sandbox_seconds": 90}))));
    let key = waiting(&f).await;
    f.service
        .report_run(
            &f.run_agent_cx(1, RUN),
            RUN,
            ReportRun {
                summary: "Done.".to_owned(),
                result: None,
            },
        )
        .await
        .unwrap();
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "succeeded");
    assert_eq!(col(&f, &key, 1, "usage").await["sandbox_seconds"], 90);
    assert_eq!(f.host.usage_asks.lock().unwrap().as_slice(), ["TH-1"]);
}

#[tokio::test]
async fn usage_the_outcome_carries_wins_and_is_not_asked_for() {
    let f = Fx::new().await;
    f.host
        .script_usage(Ok(Some(json!({"sandbox_seconds": 90}))));
    let key = waiting(&f).await;
    f.service
        .sandbox_finished(&threads(&f), RUN, done())
        .await
        .unwrap();
    f.drain_now().await;
    assert_eq!(col(&f, &key, 1, "usage").await["sandbox_seconds"], 421);
    assert!(f.host.usage_asks.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_failing_usage_call_still_succeeds_the_run() {
    let f = Fx::new().await;
    f.host.script_usage(Err(HostError::Timeout));
    let key = waiting(&f).await;
    f.service
        .report_run(
            &f.run_agent_cx(1, RUN),
            RUN,
            ReportRun {
                summary: "Done.".to_owned(),
                result: None,
            },
        )
        .await
        .unwrap();
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "succeeded");
    assert_eq!(col(&f, &key, 1, "summary").await, "Done.");
    assert_eq!(col(&f, &key, 1, "usage").await, json!({}));
}

#[tokio::test]
async fn no_worker_grant_is_issued_for_a_sandbox_run() {
    let f = Fx::new().await;
    let key = waiting(&f).await;
    assert_eq!(col(&f, &key, 1, "grant_id").await, Value::Null);
}

#[tokio::test]
async fn a_test_run_asks_the_host_for_record_only_policies() {
    let f = Fx::new().await;
    let key = published(&f, sandbox_def("Triage.")).await;
    run_test(&f, &key).await;
    f.drain_now().await;
    let request = f.host.starts.lock().unwrap()[0].clone();
    assert_eq!(request.mode, wrapt_loops_api::RunMode::Test);
    assert_eq!(request.policies, json!({"*": {"mode": "record_only"}}));
}

#[tokio::test]
async fn a_transient_host_error_is_retried_and_one_session_exists() {
    let f = Fx::new().await;
    f.host.fail_starts([HostError::Busy, HostError::Boot]);
    let key = published(&f, sandbox_def("Triage.")).await;
    run_now(&f, &key).await;
    f.drain_now().await;
    assert_eq!(
        status(&f, &key, 1).await,
        "running",
        "sleeping before the retry"
    );
    // The retries wait 1 and 4 minutes; the third start succeeds.
    for _ in 0..3 {
        f.clock.advance(jiff::SignedDuration::from_secs(5 * 60));
        f.drain_now().await;
    }
    assert_eq!(f.host.start_calls(), 3);
    assert_eq!(
        f.host.sessions.lock().unwrap().len(),
        1,
        "one session per run ref"
    );
    assert_eq!(col(&f, &key, 1, "thread_ref").await, "TH-1");
    // The retry is idempotent by run reference: a repeated start returns the same thread.
    let again = f.host.starts.lock().unwrap().last().cloned().unwrap();
    assert_eq!(again.run_ref, RUN);
}

#[tokio::test]
async fn a_permanent_host_error_fails_the_run_with_an_executor_error() {
    let f = Fx::new().await;
    f.host.fail_starts([HostError::Rejected]);
    let key = published(&f, sandbox_def("Triage.")).await;
    run_now(&f, &key).await;
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "failed");
    assert_eq!(col(&f, &key, 1, "error_class").await, "executor_error");
    assert_eq!(f.host.start_calls(), 1);
    assert_eq!(stop_jobs(&f).await, 0, "no session, nothing to stop");
}

#[tokio::test]
async fn sandbox_finished_completes_the_run_with_summary_result_and_usage() {
    let f = Fx::new().await;
    let key = waiting(&f).await;
    f.service
        .sandbox_finished(&threads(&f), RUN, done())
        .await
        .unwrap();
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "succeeded");
    assert_eq!(col(&f, &key, 1, "summary").await, "Fixed 2 errors.");
    assert_eq!(col(&f, &key, 1, "result").await, json!({"fixed": 2}));
    let usage = col(&f, &key, 1, "usage").await;
    assert_eq!(usage["sandbox_seconds"], 421);
    assert_eq!(usage["input_tokens"], 1200);
    // The host is cleaned up through the durable job.
    assert_eq!(stop_jobs(&f).await, 1);
    f.drain_now().await;
    assert_eq!(f.host.stops.lock().unwrap().as_slice(), ["TH-1"]);
}

#[tokio::test]
async fn a_failed_outcome_fails_the_run_with_its_message() {
    let f = Fx::new().await;
    let key = waiting(&f).await;
    f.service
        .sandbox_finished(&threads(&f), RUN, failed())
        .await
        .unwrap();
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "failed");
    assert_eq!(col(&f, &key, 1, "error_class").await, "executor_error");
    assert_eq!(
        col(&f, &key, 1, "error_message").await,
        "The session crashed."
    );
    assert_eq!(col(&f, &key, 1, "usage").await["sandbox_seconds"], 12);
    assert_eq!(stop_jobs(&f).await, 1);
}

#[tokio::test]
async fn the_run_agent_ends_its_own_run_by_reporting() {
    let f = Fx::new().await;
    let key = waiting(&f).await;
    let agent = f.run_agent_cx(1, RUN);
    f.service
        .report_run(
            &agent,
            RUN,
            ReportRun {
                summary: "Triaged 3 errors.".to_owned(),
                result: Some(json!({"triaged": 3})),
            },
        )
        .await
        .unwrap();
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "succeeded");
    assert_eq!(col(&f, &key, 1, "summary").await, "Triaged 3 errors.");
    assert_eq!(col(&f, &key, 1, "result").await, json!({"triaged": 3}));
    assert_eq!(stop_jobs(&f).await, 1);
}

#[tokio::test]
async fn a_second_finish_is_a_no_op() {
    let f = Fx::new().await;
    let key = waiting(&f).await;
    let system = threads(&f);
    f.service
        .sandbox_finished(&system, RUN, done())
        .await
        .unwrap();
    // Before the run consumed the signal and after it: both answer ok and change nothing.
    f.service
        .sandbox_finished(&system, RUN, failed())
        .await
        .unwrap();
    f.drain_now().await;
    f.service
        .sandbox_finished(&system, RUN, failed())
        .await
        .unwrap();
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "succeeded");
    assert_eq!(col(&f, &key, 1, "summary").await, "Fixed 2 errors.");
    let signals: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs.workflow_signal WHERE name = 'loops.sandbox_finished'",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(signals, 1);
    assert_eq!(stop_jobs(&f).await, 1);
}

#[tokio::test]
async fn without_a_signal_the_wall_clock_stops_the_host_and_times_the_run_out() {
    let f = Fx::new().await;
    let key = waiting(&f).await;
    f.drain().await;
    assert_eq!(status(&f, &key, 1).await, "timed_out");
    assert_eq!(col(&f, &key, 1, "error_class").await, "timeout");
    assert_eq!(stop_jobs(&f).await, 1, "exactly one durable stop job");
    assert!(f.host.stops.lock().unwrap().iter().all(|t| t == "TH-1"));
    assert!(!f.host.stops.lock().unwrap().is_empty());
}

#[tokio::test]
async fn only_the_system_may_report_a_finished_session() {
    let f = Fx::new().await;
    let key = waiting(&f).await;
    for cx in [
        f.cx(member(1)),
        f.admin_cx(),
        f.run_agent_cx(1, RUN),
        f.agent_cx(1, wrapt_core::actor::AgentKind::Thread),
    ] {
        assert_eq!(
            f.service
                .sandbox_finished(&cx, RUN, done())
                .await
                .unwrap_err(),
            LoopsError::Forbidden
        );
    }
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "running");
}

#[tokio::test]
async fn a_run_that_is_not_a_running_sandbox_run_cannot_be_finished() {
    let f = Fx::new().await;
    let key = published(&f, super::support::digest_def()).await;
    run_now(&f, &key).await;
    f.drain_now().await;
    let system = threads(&f);
    assert!(
        f.service
            .sandbox_finished(&system, "L-1/run-1", done())
            .await
            .is_err(),
        "a workflow run is not a sandbox run"
    );
    assert_eq!(
        f.service
            .sandbox_finished(&system, "L-1/run-9", done())
            .await
            .unwrap_err(),
        LoopsError::NotFound
    );
    assert_eq!(
        f.service
            .sandbox_finished(&system, "nonsense", done())
            .await
            .unwrap_err(),
        LoopsError::NotFound
    );
}

#[tokio::test]
async fn an_unavailable_host_refuses_publishing_and_running() {
    let f = Fx::new().await;
    // Published while the host exists; the host goes away.
    let key = published(&f, sandbox_def("Triage.")).await;
    f.host.set_available(false);
    let err = f
        .service
        .run(
            &f.cx(member(1)),
            &key,
            wrapt_loops_api::RunLoop {
                mode: wrapt_loops_api::RunMode::Normal,
                version: wrapt_loops_api::RunVersion::Current,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, LoopsError::ClassUnavailable(_)), "{err:?}");
    f.create("Another", sandbox_def("x")).await;
    let err = f.publish_as(&f.cx(member(1)), "L-2").await.unwrap_err();
    assert_eq!(err.code(), "class_unavailable");
    assert!(err.to_string().contains("sandbox host"), "{err}");
    assert_eq!(f.host.start_calls(), 0);
}

#[tokio::test]
async fn a_sandbox_template_is_unavailable_without_a_host_or_its_connection() {
    let f = Fx::new().await;
    let me = f.cx(member(1));
    let triage = |all: Vec<wrapt_loops_api::TemplateInfo>| {
        all.into_iter()
            .find(|t| t.id == super::support::TRIAGE)
            .unwrap()
    };
    assert!(triage(f.service.templates(&me).await.unwrap()).available);
    f.host.set_available(false);
    let info = triage(f.service.templates(&me).await.unwrap());
    assert!(!info.available);
    assert!(
        info.missing.contains(&"sandbox host".to_owned()),
        "{:?}",
        info.missing
    );
    assert_eq!(
        info.available_in.as_deref(),
        Some("With the Acme connection and sandbox threads")
    );
    let bare = Fx::with_caps(wrapt_loops::Capabilities {
        integrations: Default::default(),
        ..super::support::all_caps()
    })
    .await;
    let info = triage(bare.service.templates(&bare.cx(member(1))).await.unwrap());
    assert_eq!(info.missing, ["integration acme"]);
}

#[tokio::test]
async fn a_template_precondition_fails_while_there_is_no_connection() {
    let f = Fx::new().await;
    let key = published(
        &f,
        LoopDefinition {
            template: Some(super::support::TRIAGE.to_owned()),
            ..LoopDefinition::default()
        },
    )
    .await;
    run_now(&f, &key).await;
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "failed");
    assert_eq!(col(&f, &key, 1, "error_class").await, "precondition_error");
    assert_eq!(
        col(&f, &key, 1, "error_message").await,
        "the Acme connection is not available"
    );
    assert_eq!(f.host.start_calls(), 0);
}

fn acme_def(instructions: &str) -> LoopDefinition {
    LoopDefinition {
        reads: ReadsDecl {
            integrations: vec!["acme".to_owned()],
            ..ReadsDecl::default()
        },
        ..sandbox_def(instructions)
    }
}

#[tokio::test]
async fn the_request_carries_the_declared_integrations() {
    let f = Fx::new().await;
    let key = published(&f, acme_def("Triage.")).await;
    run_now(&f, &key).await;
    f.drain_now().await;
    let request = f.host.starts.lock().unwrap()[0].clone();
    assert_eq!(request.integrations, ["acme"]);
}

/// The host starts the session, but the step's commit is lost: the run has the `host.starting`
/// marker and no recorded thread.
async fn lost_start(f: &Fx, key: &str) {
    sqlx::query(
        "UPDATE loops.run SET thread_ref = NULL
         WHERE loop_id = (SELECT id FROM loops.loop WHERE number = $1)",
    )
    .bind(super::support::runs::number(key))
    .execute(f.test.admin())
    .await
    .unwrap();
}

async fn marker_count(f: &Fx, kind: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM loops.run_event WHERE kind = $1")
        .bind(kind)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_marker_is_committed_before_the_host_is_called() {
    let f = Fx::new().await;
    let _ = waiting(&f).await;
    assert_eq!(marker_count(&f, "host.starting").await, 1);
    assert_eq!(marker_count(&f, "host.start_refused").await, 0);
}

#[tokio::test]
async fn a_cancelled_run_without_a_recorded_thread_is_stopped_by_reference() {
    let f = Fx::new().await;
    let key = waiting(&f).await;
    lost_start(&f, &key).await;
    f.service
        .cancel_run(&f.cx(member(1)), &key, 1)
        .await
        .unwrap();
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "cancelled");
    assert_eq!(stop_jobs(&f).await, 1);
    let args: Value = sqlx::query_scalar(
        "SELECT args FROM jobs.job WHERE kind = 'loops.stop_host' ORDER BY created_at DESC LIMIT 1",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(args["run_ref"], RUN);
    assert!(args.get("thread_ref").is_none() || args["thread_ref"].is_null());
    f.drain_now().await;
    assert_eq!(f.host.run_stops.lock().unwrap().as_slice(), [RUN]);
    assert!(f.host.stops.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_cancelled_run_after_a_lost_start_stores_the_hosts_usage() {
    let f = Fx::new().await;
    f.host
        .script_usage(Ok(Some(json!({"sandbox_seconds": 57}))));
    let key = waiting(&f).await;
    lost_start(&f, &key).await;
    f.service
        .cancel_run(&f.cx(member(1)), &key, 1)
        .await
        .unwrap();
    f.drain_now().await;
    f.drain_now().await;
    assert_eq!(f.host.run_stops.lock().unwrap().as_slice(), [RUN]);
    assert_eq!(f.host.run_usage_asks.lock().unwrap().as_slice(), [RUN]);
    assert_eq!(col(&f, &key, 1, "usage").await["sandbox_seconds"], 57);
}

#[tokio::test]
async fn a_timed_out_run_without_a_recorded_thread_is_stopped_by_reference() {
    let f = Fx::new().await;
    let key = waiting(&f).await;
    lost_start(&f, &key).await;
    f.drain().await;
    assert_eq!(status(&f, &key, 1).await, "timed_out");
    assert_eq!(stop_jobs(&f).await, 1);
    assert_eq!(f.host.run_stops.lock().unwrap().as_slice(), [RUN]);
}

#[tokio::test]
async fn a_refused_start_leaves_nothing_to_stop() {
    let f = Fx::new().await;
    f.host.fail_starts([HostError::Rejected]);
    let key = published(&f, sandbox_def("Triage.")).await;
    run_now(&f, &key).await;
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "failed");
    assert_eq!(marker_count(&f, "host.start_refused").await, 1);
    assert_eq!(stop_jobs(&f).await, 0);
}

#[tokio::test]
async fn a_cancelled_run_stores_the_hosts_usage_after_the_stop() {
    let f = Fx::new().await;
    f.host
        .script_usage(Ok(Some(json!({"sandbox_seconds": 33}))));
    let key = waiting(&f).await;
    f.service
        .cancel_run(&f.cx(member(1)), &key, 1)
        .await
        .unwrap();
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "cancelled");
    assert_eq!(f.host.stops.lock().unwrap().as_slice(), ["TH-1"]);
    assert_eq!(col(&f, &key, 1, "usage").await["sandbox_seconds"], 33);
}

#[tokio::test]
async fn a_timed_out_run_stores_the_hosts_usage_and_a_run_with_usage_keeps_its_own() {
    let f = Fx::new().await;
    f.host
        .script_usage(Ok(Some(json!({"sandbox_seconds": 3600}))));
    let key = waiting(&f).await;
    f.drain().await;
    assert_eq!(status(&f, &key, 1).await, "timed_out");
    assert_eq!(col(&f, &key, 1, "usage").await["sandbox_seconds"], 3600);

    // A run that ended with usage of its own keeps it.
    let key = published(&f, sandbox_def("Second.")).await;
    run_now(&f, &key).await;
    f.drain_now().await;
    f.service
        .sandbox_finished(&threads(&f), "L-2/run-1", done())
        .await
        .unwrap();
    f.drain_now().await;
    f.drain_now().await;
    assert_eq!(col(&f, &key, 1, "usage").await["sandbox_seconds"], 421);
}

// ----- the machine names a project (threads-ux-v2 D9, task D4) -----------------------------------

fn with_machine(machine: Value) -> LoopDefinition {
    LoopDefinition {
        machine: Some(machine),
        ..sandbox_def("Triage the errors.")
    }
}

#[tokio::test]
async fn a_new_definition_names_a_project_and_the_host_gets_it() {
    let f = Fx::new().await;
    let project = "019a0000-0000-7000-8000-0000000000b1";
    let key = published(
        &f,
        with_machine(json!({"size": "8x32", "project": project, "branch": "weekly"})),
    )
    .await;
    run_now(&f, &key).await;
    f.drain_now().await;
    let request = f.host.starts.lock().unwrap()[0].clone();
    assert_eq!(
        request.machine,
        json!({"size": "8x32", "project": project, "branch": "weekly"})
    );
}

/// PJ8e (ADR-0112 "In N+2 `machine.project` is ignored with a warning in the run log"): whether
/// the stored value names a platform project, a legacy Threads project or nothing, the run log
/// carries one warning entry; a machine without `project` writes none.
#[tokio::test]
async fn a_machine_project_is_ignored_with_a_warning_in_the_run_log() {
    for value in ["Website", "019a0000-0000-7000-8000-0000000000b1", "shop"] {
        let f = Fx::new().await;
        let key = published(&f, with_machine(json!({"size": "8x32", "project": value}))).await;
        run_now(&f, &key).await;
        f.drain_now().await;
        assert_eq!(status(&f, &key, 1).await, "running", "{value}");
        assert_eq!(
            marker_count(&f, "machine.project_ignored").await,
            1,
            "{value}"
        );
        let payload: Value = sqlx::query_scalar(
            "SELECT payload FROM loops.run_event WHERE kind = 'machine.project_ignored'",
        )
        .fetch_one(f.test.admin())
        .await
        .unwrap();
        assert_eq!(payload["machine_project"], value);
        assert!(payload["warning"].as_str().unwrap().contains("ignored"));
    }
    let f = Fx::new().await;
    let key = published(&f, with_machine(json!({"size": "8x32"}))).await;
    run_now(&f, &key).await;
    f.drain_now().await;
    assert_eq!(marker_count(&f, "machine.project_ignored").await, 0);
}

#[tokio::test]
async fn a_new_definition_with_machine_repos_is_refused_at_machine_repos() {
    let f = Fx::new().await;
    let err = f
        .service
        .create(
            &f.cx(member(1)),
            wrapt_loops_api::CreateLoop {
                project: None,
                name: "Fictional loop".to_owned(),
                task_ref: None,
                definition: with_machine(json!({"repos": [{"repo": "acme/app"}]})),
                keep_unavailable_plugin_tools: false,
            },
        )
        .await
        .unwrap_err();
    let pointers: Vec<String> = err
        .field_errors()
        .iter()
        .map(|e| e.pointer.clone())
        .collect();
    assert_eq!(pointers, ["/definition/machine/repos"]);
    // A project that is not text is refused; a slug or a legacy name is not (ADR-0112).
    let err = f
        .service
        .create(
            &f.cx(member(1)),
            wrapt_loops_api::CreateLoop {
                project: None,
                name: "Fictional loop".to_owned(),
                task_ref: None,
                definition: with_machine(json!({"project": 5})),
                keep_unavailable_plugin_tools: false,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.field_errors()[0].pointer, "/definition/machine/project");
}

#[tokio::test]
async fn a_stored_version_with_machine_repos_still_runs_and_the_host_gets_its_repos() {
    let f = Fx::new().await;
    let key = published(&f, sandbox_def("Triage the errors.")).await;
    let legacy = json!({"repos": [{"repo": "acme/app", "base_branch": "trunk"}]});
    sqlx::query("UPDATE loops.loop_version SET machine = $1")
        .bind(&legacy)
        .execute(f.test.admin())
        .await
        .unwrap();
    run_now(&f, &key).await;
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "running");
    let request = f.host.starts.lock().unwrap()[0].clone();
    assert_eq!(request.machine, legacy);
}
