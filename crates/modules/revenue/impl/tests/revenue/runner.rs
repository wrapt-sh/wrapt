//! The `DbtRunner` seam and its fake (plan DT7c D12, task F2).

use std::collections::BTreeMap;
use std::sync::Arc;

use wrapt_revenue::testing::{FakeRunner, RunScript};
use wrapt_revenue::{
    DbtCommand, DbtInvocation, DbtRunner, NoRunner, RunnerError, RunnerState, isolation_settings,
    parse_run_results,
};

use crate::support::clickhouse;

fn invocation(db: &str, command: DbtCommand) -> DbtInvocation {
    DbtInvocation {
        build_db: db.to_owned(),
        command,
        vars: BTreeMap::from([("raw_cutoff".to_owned(), "2026-07-01 09:58:00".to_owned())]),
        timezone: "Europe/London".to_owned(),
        settings: isolation_settings(),
    }
}

#[tokio::test]
async fn the_fake_scripts_exit_codes_polls_and_artefacts() {
    let runner = FakeRunner::new();
    runner.script(RunScript {
        running_polls: 2,
        lost: false,
        code: 1,
        manifest: b"{\"nodes\":{}}".to_vec(),
        run_results: br#"{"results":[
            {"status":"success","unique_id":"model.harness_revenue.mrr_daily"},
            {"status":"fail","unique_id":"test.harness_revenue.ledger_sums.abcd"}]}"#
            .to_vec(),
    });
    let handle = runner
        .start(invocation("revenue_b1", DbtCommand::Run))
        .await
        .unwrap();
    assert_eq!(runner.poll(&handle).await.unwrap(), RunnerState::Running);
    assert_eq!(runner.poll(&handle).await.unwrap(), RunnerState::Running);
    assert_eq!(
        runner.poll(&handle).await.unwrap(),
        RunnerState::Exited { code: 1 }
    );
    let artefacts = runner.artefacts(&handle).await.unwrap();
    assert_eq!(artefacts.manifest, b"{\"nodes\":{}}");
    let summary = parse_run_results(&artefacts.run_results).unwrap();
    assert_eq!(
        (
            summary.models_ok,
            summary.tests_passed,
            summary.tests_failed
        ),
        (1, 0, 1)
    );
    assert_eq!(summary.failed_tests, ["ledger_sums"]);
    runner.cleanup(&handle).await.unwrap();
    assert_eq!(runner.cleaned(), std::slice::from_ref(&handle.0));
    assert!(runner.poll(&handle).await.is_err());
    // The next start takes the default script: exit 0 at once.
    let second = runner
        .start(invocation(
            "revenue_b2",
            DbtCommand::Test {
                select: "tag:critical".into(),
            },
        ))
        .await
        .unwrap();
    assert_eq!(
        runner.poll(&second).await.unwrap(),
        RunnerState::Exited { code: 0 }
    );
    let seen = runner.invocations();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[1].build_db, "revenue_b2");
}

#[tokio::test]
async fn a_scripted_start_failure_is_reported_once() {
    let runner = FakeRunner::new();
    runner.fail_next_start();
    let error = runner
        .start(invocation("revenue_b1", DbtCommand::Run))
        .await
        .unwrap_err();
    assert!(matches!(error, RunnerError::Failed(_)));
    assert!(
        runner
            .start(invocation("revenue_b1", DbtCommand::Run))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn the_none_runner_is_not_configured_and_refuses_to_start() {
    let none = NoRunner;
    assert!(!none.configured());
    assert_eq!(
        none.start(invocation("revenue_b1", DbtCommand::Run))
            .await
            .unwrap_err(),
        RunnerError::Unavailable
    );
    assert!(FakeRunner::new().configured());
}

#[tokio::test]
async fn the_start_hook_runs_sql_in_the_build_database() {
    let Some(ch) = clickhouse("runner_hook").await else {
        return;
    };
    let client = ch.handle.client().clone();
    let runner = FakeRunner::new();
    runner.on_start(Arc::new(move |inv: DbtInvocation| {
        let client = client.clone();
        Box::pin(async move {
            let db = &inv.build_db;
            client
                .query_raw(&format!("CREATE DATABASE IF NOT EXISTS {db}"))
                .execute()
                .await
                .map_err(|e| e.to_string())?;
            client
                .query_raw(&format!(
                    "CREATE TABLE {db}.marker (n UInt8) ENGINE = Memory"
                ))
                .execute()
                .await
                .map_err(|e| e.to_string())?;
            Ok(())
        })
    }));
    let db = format!("{}_hook", ch.raw().strip_suffix("_raw").unwrap());
    runner
        .start(invocation(&db, DbtCommand::Run))
        .await
        .unwrap();
    let tables = ch
        .strings(&format!(
            "SELECT name FROM system.tables WHERE database = '{db}'"
        ))
        .await;
    assert_eq!(tables, ["marker"]);
    ch.handle
        .client()
        .query_raw(&format!("DROP DATABASE {db}"))
        .execute()
        .await
        .unwrap();
}
