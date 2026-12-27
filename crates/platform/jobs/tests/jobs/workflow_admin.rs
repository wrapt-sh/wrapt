//! SV9 T4.1: the workflow admin library reads complete histories and bounded run lists.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use serde_json::json;
use support::workflows::*;
use wrapt_core::time::Clock;
use wrapt_db::Tx;
use wrapt_fixture_widgets::SCHEMA as WIDGETS;
use wrapt_jobs::{
    JobState, JobsError, MAX_LIST_LIMIT, RunFilter, RunId, RunState, StartOptions, Workflow,
};

#[tokio::test]
async fn get_returns_run_columns_ordered_steps_signals_and_linked_jobs_with_errors() {
    let env = setup::<Engine>(Arc::new(Script::default())).await;
    let now = env.clock.now();
    let deadline = plus(now, 3600);
    let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    let run = env
        .jobs
        .workflows()
        .start_with::<Flow<Engine>>(
            &mut tx,
            "W-42",
            &json!({"mode":"await"}),
            StartOptions {
                deadline: Some(deadline),
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let unrelated = start::<Engine>(&env, "complete").await;
    let first = current(&env, run).await;
    expire(&env, first, 3).await;
    reap(&env).await;
    worker(&env).run_once().await.unwrap();

    let waiting = env
        .jobs
        .workflows()
        .get(&env.db, &env.cx, run)
        .await
        .unwrap();
    assert_eq!(waiting.run.id, run);
    assert_eq!(waiting.run.kind, Flow::<Engine>::KIND);
    assert_eq!(waiting.run.version, 1);
    assert_eq!(waiting.run.subject_ref, "W-42");
    assert_eq!(
        (
            waiting.run.state,
            waiting.run.step.as_str(),
            waiting.run.seq
        ),
        (RunState::Waiting, "finish", 2)
    );
    assert_eq!(waiting.run.waiting_for.as_deref(), Some("review.decided"));
    assert_eq!(waiting.run.timeout_step.as_deref(), Some("third"));
    assert_eq!(waiting.run.wake_at, Some(plus(now, 30)));
    assert_eq!(
        waiting.run.resume,
        Some(json!({"step":"finish","queue":"default","max_attempts":3}))
    );
    assert_eq!(waiting.run.deadline, Some(deadline));
    assert_eq!(waiting.run.current_job_id, Some(current(&env, run).await));
    assert_eq!(
        waiting.run.actor,
        serde_json::to_value(env.cx.actor()).unwrap()
    );
    assert_eq!(waiting.run.correlation_id, env.cx.correlation_id());
    assert_eq!((waiting.run.started_at, waiting.run.updated_at), (now, now));
    assert_eq!((waiting.run.finished_at, waiting.run.error), (None, None));
    assert!(waiting.signals.is_empty());

    // Insert in a different order from received_at, with a tie that must sort by id.
    env.clock.set(plus(now, 2));
    let later = signal(&env, run, "audit.received", &json!({"ordinal":3})).await;
    env.clock.set(plus(now, 1));
    let decided = signal(&env, run, "review.decided", &json!({"approved":true})).await;
    let tied = signal(&env, run, "audit.received", &json!({"ordinal":2})).await;
    drain(&env).await;
    let view = env
        .jobs
        .workflows()
        .get(&env.db, &env.cx, run)
        .await
        .unwrap();
    assert_eq!(view.run.state, RunState::Completed);
    assert_eq!(view.run.data["signal"], json!({"approved":true}));
    assert_eq!(view.run.finished_at, Some(plus(now, 1)));
    assert_eq!(view.run.current_job_id, None);
    assert_eq!(view.steps.iter().map(|s| s.seq).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(
        view.steps
            .iter()
            .map(|s| s.step.as_str())
            .collect::<Vec<_>>(),
        ["prepare", "finish"]
    );
    for step in &view.steps {
        assert_eq!(step.run_id, run);
        assert_eq!(step.state, "committed");
        assert!(step.outcome.is_some());
        assert!(step.error.is_none());
        assert!(step.started_at <= step.finished_at);
        assert!(step.applied_at.is_some());
        assert!(view.jobs.iter().any(|j| j.id == step.job_id));
    }
    assert_eq!(view.steps[0].attempt, 2);
    let mut tied_ids = [decided, tied];
    tied_ids.sort_by_key(wrapt_jobs::SignalId::as_uuid);
    assert_eq!(
        view.signals.iter().map(|s| s.id).collect::<Vec<_>>(),
        [tied_ids[0], tied_ids[1], later]
    );
    let consumed = view.signals.iter().find(|s| s.id == decided).unwrap();
    assert_eq!(consumed.run_id, run);
    assert_eq!(consumed.name, "review.decided");
    assert_eq!(consumed.payload, json!({"approved":true}));
    assert_eq!(
        consumed.actor,
        serde_json::to_value(env.cx.actor()).unwrap()
    );
    assert_eq!(consumed.received_at, plus(now, 1));
    assert_eq!(consumed.consumed_at, Some(plus(now, 1)));
    assert_eq!(consumed.consumed_seq, Some(2));
    assert!(
        view.signals
            .iter()
            .filter(|s| s.id != decided)
            .all(|s| s.consumed_at.is_none() && s.consumed_seq.is_none())
    );
    let mut expected = Vec::new();
    for job in run_jobs(&env, run).await {
        let id = serde_json::from_value(job["id"].clone()).unwrap();
        expected.push(env.jobs.get(&env.db, &env.cx, id).await.unwrap());
    }
    assert_eq!(view.jobs, expected);
    assert_eq!(
        view.jobs.len(),
        4,
        "step, deadline, timer, resumed step; delivery is not linked"
    );
    let retried = view.jobs.iter().find(|j| j.id == first).unwrap();
    assert_eq!(retried.state, JobState::Completed);
    assert_eq!(retried.errors[0]["code"], "lease_expired");
    assert!(
        view.jobs
            .iter()
            .all(|j| j.args["run_id"] != json!(unrelated))
    );
}

#[tokio::test]
async fn get_includes_failed_fence_records_and_returns_not_found_for_an_unknown_run() {
    let env = setup::<Engine>(Arc::new(Script::default())).await;
    let run = start::<Engine>(&env, "permanent").await;
    drain(&env).await;
    let view = env
        .jobs
        .workflows()
        .get(&env.db, &env.cx, run)
        .await
        .unwrap();
    assert_eq!(view.run.state, RunState::Failed);
    assert_eq!(view.run.error.as_deref(), Some("fixture: cannot proceed"));
    assert_eq!(view.steps.len(), 1);
    assert_eq!(view.steps[0].state, "failed");
    assert_eq!(view.steps[0].attempt, 0);
    assert_eq!(view.steps[0].error, view.run.error);
    assert!(view.steps[0].outcome.is_none());
    assert_eq!(view.jobs[0].state, JobState::Discarded);
    assert_eq!(view.jobs[0].errors[0]["code"], "fixture");
    assert!(matches!(
        env.jobs
            .workflows()
            .get(&env.db, &env.cx, RunId::new())
            .await,
        Err(JobsError::NotFound)
    ));
}

#[tokio::test]
async fn list_filters_kind_state_and_subject_and_orders_newest_first() {
    let env = setup::<Engine>(Arc::new(Script::default())).await;
    let first = start::<Engine>(&env, "complete").await;
    worker(&env).run_once().await.unwrap();
    env.clock.set(plus(env.clock.now(), 1));
    let second = start::<Engine>(&env, "complete").await;
    env.clock.set(plus(env.clock.now(), 1));
    let third = start::<Engine>(&env, "complete").await;
    sqlx::query("UPDATE jobs.workflow_run SET kind='widgets.other', subject_ref='W-2' WHERE id=$1")
        .bind(third.as_uuid())
        .execute(env.test.admin())
        .await
        .unwrap();
    let list = |kind: Option<&str>, state, subject: Option<&str>| RunFilter {
        kind: kind.map(str::to_owned),
        state,
        subject_ref: subject.map(str::to_owned),
        limit: MAX_LIST_LIMIT,
    };
    for (filter, expected) in [
        (list(None, None, None), vec![third, second, first]),
        (
            list(Some(Flow::<Engine>::KIND), None, None),
            vec![second, first],
        ),
        (
            list(None, Some(RunState::Running), None),
            vec![third, second],
        ),
        (list(None, None, Some("W-1")), vec![second, first]),
        (
            list(
                Some(Flow::<Engine>::KIND),
                Some(RunState::Running),
                Some("W-1"),
            ),
            vec![second],
        ),
        (
            list(
                Some(Flow::<Engine>::KIND),
                Some(RunState::Completed),
                Some("W-2"),
            ),
            vec![],
        ),
    ] {
        let rows = env
            .jobs
            .workflows()
            .list(&env.db, &env.cx, filter)
            .await
            .unwrap();
        assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), expected);
        for row in rows {
            assert_eq!(
                row,
                env.jobs
                    .workflows()
                    .get(&env.db, &env.cx, row.id)
                    .await
                    .unwrap()
                    .run
            );
        }
    }
}

#[tokio::test]
async fn list_clamps_the_limit_to_one_through_max_list_limit() {
    let env = setup::<Engine>(Arc::new(Script::default())).await;
    let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    for _ in 0..=MAX_LIST_LIMIT {
        env.jobs
            .workflows()
            .start::<Flow<Engine>>(&mut tx, "W-1", &json!({}))
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    for (limit, expected) in [(0, 1), (2, 2), (u32::MAX, MAX_LIST_LIMIT)] {
        let rows = env
            .jobs
            .workflows()
            .list(
                &env.db,
                &env.cx,
                RunFilter {
                    limit,
                    ..RunFilter::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), expected as usize);
    }
}
