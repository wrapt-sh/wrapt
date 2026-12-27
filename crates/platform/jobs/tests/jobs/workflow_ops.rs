//! SV9 T4.2-T4.3: workflow gauges and startup version diagnostics.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use support::Env;
use support::log;
use support::workflows::*;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_jobs::{Jobs, RunId};

async fn stored_run(
    env: &Env,
    kind: &str,
    version: i64,
    state: &str,
    wake_at: Option<Timestamp>,
    finished: bool,
) -> RunId {
    let run = start::<Engine>(env, "complete").await;
    sqlx::query("UPDATE jobs.workflow_run SET kind=$2, version=$3, state=$4, wake_at=$5, finished_at=$6 WHERE id=$1")
        .bind(run.as_uuid()).bind(kind).bind(version).bind(state).bind(wake_at)
        .bind(finished.then_some(env.clock.now())).execute(env.test.admin()).await.unwrap();
    run
}

#[tokio::test]
async fn reaper_samples_live_workflows_and_strictly_overdue_waits_using_the_clock() {
    let env = setup::<Engine>(Arc::new(Script::default())).await;
    let now = env.clock.now();
    stored_run(
        &env,
        "widgets.workflow",
        1,
        "running",
        Some(plus(now, -900)),
        false,
    )
    .await;
    for wake in [
        Some(plus(now, -301)),
        Some(plus(now, -300)),
        Some(plus(now, -299)),
        Some(plus(now, 10)),
        None,
    ] {
        stored_run(&env, "widgets.workflow", 1, "waiting", wake, false).await;
    }
    stored_run(
        &env,
        "widgets.unknown",
        7,
        "waiting",
        Some(plus(now, -900)),
        false,
    )
    .await;
    for state in ["completed", "failed", "cancelled"] {
        stored_run(
            &env,
            "widgets.workflow",
            1,
            state,
            Some(plus(now, -900)),
            true,
        )
        .await;
    }
    reap(&env).await;
    let snap = env.jobs.metrics().snapshot();
    assert_eq!(
        snap.workflow_runs[&("widgets.workflow".into(), "running".into())],
        1
    );
    assert_eq!(
        snap.workflow_runs[&("widgets.workflow".into(), "waiting".into())],
        5
    );
    assert_eq!(snap.workflow_runs_overdue["widgets.workflow"], 1);
    assert_eq!(
        snap.workflow_runs[&("widgets.unknown".into(), "running".into())],
        0
    );
    assert_eq!(
        snap.workflow_runs[&("widgets.unknown".into(), "waiting".into())],
        1
    );
    assert_eq!(snap.workflow_runs_overdue["widgets.unknown"], 1);
    assert!(
        snap.workflow_runs
            .keys()
            .all(|(_, state)| state == "running" || state == "waiting")
    );
    env.clock.set(plus(now, 1));
    reap(&env).await;
    assert_eq!(
        env.jobs.metrics().snapshot().workflow_runs_overdue["widgets.workflow"],
        2
    );
    assert_eq!(wrapt_jobs::metrics::WORKFLOW_RUNS, "workflow_runs");
    assert_eq!(
        wrapt_jobs::metrics::WORKFLOW_RUNS_OVERDUE,
        "workflow_runs_overdue"
    );
}

#[tokio::test]
async fn workflow_gauges_reset_to_zero_even_for_a_kind_no_longer_in_the_sample() {
    let env = setup::<Engine>(Arc::new(Script::default())).await;
    let run = stored_run(
        &env,
        "widgets.unknown",
        1,
        "waiting",
        Some(plus(env.clock.now(), -301)),
        false,
    )
    .await;
    reap(&env).await;
    assert_eq!(
        env.jobs.metrics().snapshot().workflow_runs_overdue["widgets.unknown"],
        1
    );
    sqlx::query("UPDATE jobs.workflow_run SET state='completed', finished_at=$2 WHERE id=$1")
        .bind(run.as_uuid())
        .bind(env.clock.now())
        .execute(env.test.admin())
        .await
        .unwrap();
    reap(&env).await;
    let snap = env.jobs.metrics().snapshot();
    for kind in ["widgets.workflow", "widgets.unknown"] {
        for state in ["running", "waiting"] {
            assert_eq!(snap.workflow_runs[&(kind.into(), state.into())], 0);
        }
        assert_eq!(snap.workflow_runs_overdue[kind], 0);
    }
}

#[tokio::test]
async fn check_lists_live_versions_including_compensation_and_logs_each_unsupported_entry() {
    let mut env = setup::<Engine>(Arc::new(Script::default())).await;
    for (kind, version, state, finished) in [
        ("widgets.workflow", 1, "running", false),
        ("widgets.workflow", 2, "running", false),
        ("widgets.workflow", 2, "waiting", false),
        ("widgets.workflow", 3, "running", false),
        ("widgets.workflow", 4, "waiting", false),
        ("widgets.workflow", 1, "cancelled", false),
        ("widgets.unknown", 9, "waiting", false),
        ("widgets.unknown", 10, "cancelled", false),
        ("widgets.workflow", 7, "cancelled", true),
        ("widgets.workflow", 8, "completed", true),
        ("widgets.unknown", 11, "failed", true),
    ] {
        stored_run(&env, kind, version, state, None, finished).await;
    }
    struct V3;
    impl Definition for V3 {
        const VERSION: u32 = 3;
        const MIN_VERSION: u32 = 2;
    }
    env.jobs = Jobs::builder(env.clock.clone())
        .workflow(Arc::new(Fixture::<V3>::new()))
        .build()
        .unwrap();
    let logs = log::capture();
    let report = env.jobs.check(&env.db).await.unwrap();
    let versions = report
        .workflow_versions
        .iter()
        .map(|v| (v.kind.as_str(), v.version, v.live_runs, v.supported))
        .collect::<Vec<_>>();
    assert_eq!(
        versions,
        [
            ("widgets.unknown", 9, 1, false),
            ("widgets.unknown", 10, 1, false),
            ("widgets.workflow", 1, 2, false),
            ("widgets.workflow", 2, 2, true),
            ("widgets.workflow", 3, 1, true),
            ("widgets.workflow", 4, 1, false),
        ]
    );
    let errors = logs.errors();
    assert_eq!(errors.len(), 4, "{errors:?}");
    for entry in report.workflow_versions.iter().filter(|v| !v.supported) {
        assert!(
            errors
                .iter()
                .any(|e| e.text.contains(&format!("kind=\"{}\"", entry.kind))
                    && e.text.contains(&format!("version={} ", entry.version))
                    && e.text.contains(&format!("live_runs={} ", entry.live_runs))),
            "{entry:?}: {errors:?}"
        );
    }
    let unknown = Jobs::builder(env.clock.clone()).build().unwrap();
    let unknown_report = unknown.check(&env.db).await.unwrap();
    assert_eq!(unknown_report.workflow_versions.len(), 6);
    assert!(
        unknown_report
            .workflow_versions
            .iter()
            .all(|v| !v.supported)
    );
    assert_eq!(
        env.jobs
            .check_queues(&env.db, &["default"])
            .await
            .unwrap()
            .workflow_versions,
        report.workflow_versions
    );
}
