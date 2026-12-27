//! `list_reviews` (D16) and `report_run`.

use std::time::Duration;

use serde_json::json;
use wrapt_core::actor::AgentKind;
use wrapt_loops_api::{LoopsError, ReportRun};

use super::support::fixture_body::{Act, Op};
use super::support::runs::{col, digest, run_and_drain, run_now};
use super::support::{Fx, member};

/// Makes `count` loops and returns the keys.
async fn loops(f: &Fx, count: usize) -> Vec<String> {
    let mut keys = Vec::new();
    for _ in 0..count {
        keys.push(digest(f).await);
    }
    keys
}

#[tokio::test]
async fn reviews_list_the_pending_proposals_of_one_loop_across_its_runs_and_nothing_of_another() {
    let f = Fx::new().await;
    // L-10 exists, so a prefix match of "L-1" would wrongly list its proposals.
    let keys = loops(&f, 10).await;
    let (one, ten) = (&keys[0], &keys[9]);
    assert_eq!((one.as_str(), ten.as_str()), ("L-1", "L-10"));
    let mut runs = Vec::new();
    for i in 0..3 {
        f.script
            .then([Act::Writes(vec![Op::propose(&format!("f{i}"))])]);
        runs.push(run_and_drain(&f, one).await);
    }
    f.script.then([Act::Writes(vec![Op::propose("g")])]);
    run_and_drain(&f, ten).await;
    // The fake gate numbered them PC-1..PC-4 in order; the shell would hold them as pending.
    for (key, source) in [
        ("PC-1", "L-1/run-1"),
        ("PC-2", "L-1/run-2"),
        ("PC-3", "L-1/run-3"),
        ("PC-4", "L-10/run-1"),
    ] {
        f.proposals.put(key, source, "pending");
    }
    let me = f.cx(member(1));
    let items = f.service.list_reviews(&me, one).await.unwrap();
    let got: Vec<(&str, &str)> = items
        .iter()
        .map(|i| (i.proposal_ref.as_str(), i.run_ref.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            ("PC-3", "L-1/run-3"),
            ("PC-2", "L-1/run-2"),
            ("PC-1", "L-1/run-1")
        ],
        "newest first"
    );
    assert_eq!(items[0].kind, wrapt_loops_api::OutputKind::EntityPatch);
    let items = f.service.list_reviews(&me, ten).await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].proposal_ref, "PC-4");
    assert_eq!(runs, [1, 2, 3]);
}

#[tokio::test]
async fn a_proposal_the_reader_cannot_see_or_that_is_decided_is_left_out() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.then([Act::Writes(vec![
        Op::propose("a"),
        Op::propose("b"),
        Op::propose("c"),
    ])]);
    run_and_drain(&f, &key).await;
    f.proposals.put("PC-1", "L-1/run-1", "pending");
    f.proposals.put("PC-2", "L-1/run-1", "pending");
    f.proposals.put("PC-3", "L-1/run-1", "approved");
    f.proposals.hide("PC-2");
    let items = f
        .service
        .list_reviews(&f.cx(member(1)), &key)
        .await
        .unwrap();
    let got: Vec<&str> = items.iter().map(|i| i.proposal_ref.as_str()).collect();
    assert_eq!(got, ["PC-1"]);
}

#[tokio::test]
async fn reviews_of_a_missing_or_unreadable_loop_are_not_found() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    assert_eq!(
        f.service.list_reviews(&f.cx(member(1)), "L-99").await,
        Err(LoopsError::NotFound)
    );
    // A guest cannot read loops at all.
    assert_eq!(
        f.service
            .list_reviews(&f.cx(super::support::guest(3)), &key)
            .await,
        Err(LoopsError::NotFound)
    );
}

/// A run held open by a sleeping step.
async fn held(f: &Fx, key: &str) -> i64 {
    f.script.then([Act::Sleep(Duration::from_secs(300))]);
    let run = run_now(f, key).await;
    f.drain_now().await;
    assert_eq!(col(f, key, run.number, "status").await, "running");
    run.number
}

#[tokio::test]
async fn a_run_agent_reports_its_own_run_and_no_other_does() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    let n = held(&f, &key).await;
    let run_ref = format!("{key}/run-{n}");
    let input = || ReportRun {
        summary: "Fictional summary".into(),
        result: Some(json!({"items": 2})),
    };

    // Another run's agent, a thread's agent and a person are refused.
    let other = f.run_agent_cx(1, "L-1/run-2");
    assert_eq!(
        f.service.report_run(&other, &run_ref, input()).await,
        Err(LoopsError::Forbidden)
    );
    let thread = f.agent_cx(1, AgentKind::Thread);
    assert_eq!(
        f.service.report_run(&thread, &run_ref, input()).await,
        Err(LoopsError::Forbidden)
    );
    assert_eq!(
        f.service
            .report_run(&f.cx(member(1)), &run_ref, input())
            .await,
        Err(LoopsError::Forbidden)
    );

    let own = f.run_agent_cx(1, &run_ref);
    f.service.report_run(&own, &run_ref, input()).await.unwrap();
    assert_eq!(col(&f, &key, n, "summary").await, "Fictional summary");
    assert_eq!(col(&f, &key, n, "result").await, json!({"items": 2}));
    let outputs = super::support::runs::outputs(&f, &key, n).await;
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0].kind, "run_report");
    // Reporting again updates the report and records no second output.
    f.service
        .report_run(
            &own,
            &run_ref,
            ReportRun {
                summary: "Newer".into(),
                result: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(col(&f, &key, n, "summary").await, "Newer");
    assert_eq!(super::support::runs::outputs(&f, &key, n).await.len(), 1);
}

#[tokio::test]
async fn a_report_is_bounded_and_needs_a_running_run() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    let n = held(&f, &key).await;
    let run_ref = format!("{key}/run-{n}");
    let own = f.run_agent_cx(1, &run_ref);
    let too_long = ReportRun {
        summary: "x".repeat(501),
        result: None,
    };
    assert!(matches!(
        f.service.report_run(&own, &run_ref, too_long).await,
        Err(LoopsError::Invalid(_))
    ));
    let too_big = ReportRun {
        summary: "ok".into(),
        result: Some(json!({"blob": "y".repeat(17 * 1024)})),
    };
    assert!(matches!(
        f.service.report_run(&own, &run_ref, too_big).await,
        Err(LoopsError::Invalid(_))
    ));
    // Once the run has ended, there is nothing to report to.
    f.drain().await;
    assert_eq!(col(&f, &key, n, "status").await, "succeeded");
    let late = ReportRun {
        summary: "late".into(),
        result: None,
    };
    assert!(matches!(
        f.service.report_run(&own, &run_ref, late).await,
        Err(LoopsError::Conflict(_))
    ));
    // A run that does not exist, for an agent that claims it.
    let ghost = f.run_agent_cx(1, "L-1/run-77");
    assert_eq!(
        f.service
            .report_run(
                &ghost,
                "L-1/run-77",
                ReportRun {
                    summary: "x".into(),
                    result: None
                }
            )
            .await,
        Err(LoopsError::NotFound)
    );
}
