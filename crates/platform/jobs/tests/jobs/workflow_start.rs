//! Starting workflows in the caller's transaction (SV9 T1.4).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use serde_json::{Value, json};
use support::workflows::{Definition, Fixture, WidgetFlow};
use support::{Env, env, system_cx};
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::Tx;
use wrapt_fixture_gadgets::SCHEMA as GADGETS;
use wrapt_fixture_widgets::SCHEMA as WIDGETS;
use wrapt_jobs::{
    Generation, Jobs, JobsError, RunId, StartOptions, Workflow, WorkflowRegistration,
};

async fn setup() -> Env {
    let mut env = env().await;
    env.jobs = Jobs::builder(env.clock.clone())
        .workflow(Arc::new(WidgetFlow::new()))
        .build()
        .unwrap();
    env.jobs
        .sync(&env.db, &system_cx(env.clock.clone()), Generation(2))
        .await
        .unwrap();
    env
}

async fn row(env: &Env, run: RunId) -> Value {
    sqlx::query_scalar("SELECT to_jsonb(r) FROM jobs.workflow_run r WHERE id = $1")
        .bind(run.as_uuid())
        .fetch_one(env.test.admin())
        .await
        .unwrap()
}

async fn jobs(env: &Env) -> Vec<Value> {
    sqlx::query_scalar("SELECT to_jsonb(j) FROM jobs.job j ORDER BY kind")
        .fetch_all(env.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn start_stores_the_run_first_step_and_transaction_identity() {
    let env = setup().await;
    let data = json!({"widget": "W-1", "revision": 2});
    let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    let widget = wrapt_fixture_widgets::insert(&mut tx, "Workflow fixture", None, env.clock.now())
        .await
        .unwrap();
    let run = env
        .jobs
        .workflows()
        .start::<WidgetFlow>(&mut tx, "W-1", &data)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let run_row = row(&env, run).await;
    assert_eq!(run_row["id"], json!(run));
    assert_eq!(run_row["kind"], WidgetFlow::KIND);
    assert_eq!(run_row["version"], WidgetFlow::VERSION);
    assert_eq!(run_row["subject_ref"], "W-1");
    assert_eq!(run_row["state"], "running");
    assert_eq!(run_row["step"], WidgetFlow::START);
    assert_eq!(run_row["seq"], 1);
    assert_eq!(run_row["data"], data);
    assert_eq!(run_row["actor"], json!(env.cx.actor()));
    assert_eq!(run_row["correlation_id"], json!(env.cx.correlation_id()));
    for field in [
        "deadline",
        "waiting_for",
        "timeout_step",
        "wake_at",
        "resume",
        "finished_at",
        "error",
    ] {
        assert!(run_row[field].is_null(), "{field}: {}", run_row[field]);
    }
    for field in ["started_at", "updated_at"] {
        assert_eq!(
            run_row[field]
                .as_str()
                .unwrap()
                .parse::<Timestamp>()
                .unwrap(),
            env.clock.now()
        );
    }
    let stored = jobs(&env).await;
    assert_eq!(stored.len(), 1);
    let job = &stored[0];
    assert_eq!(run_row["current_job_id"], job["id"]);
    assert_eq!(job["workflow_run_id"], json!(run));
    assert_eq!(job["step"], WidgetFlow::START);
    assert_eq!(job["kind"], WidgetFlow::KIND);
    assert_eq!(job["queue"], "media");
    assert_eq!(job["max_attempts"], 4);
    assert_eq!(job["args"], json!({"run_id": run, "seq": 1}));
    assert_eq!(job["state"], "available");
    assert_eq!(job["attempt"], 0);
    assert_eq!(job["actor"], run_row["actor"]);
    assert_eq!(job["correlation_id"], run_row["correlation_id"]);
    for field in ["run_at", "created_at", "updated_at"] {
        assert_eq!(
            job[field].as_str().unwrap().parse::<Timestamp>().unwrap(),
            env.clock.now()
        );
    }
    let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    wrapt_fixture_widgets::get(&mut tx, widget).await.unwrap();
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn caller_rollback_removes_domain_run_step_and_deadline_jobs() {
    let env = setup().await;
    let deadline =
        Timestamp::from_jiff(env.clock.now().as_jiff() + jiff::SignedDuration::from_mins(5));
    let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    wrapt_fixture_widgets::insert(&mut tx, "Rolled back", None, env.clock.now())
        .await
        .unwrap();
    env.jobs
        .workflows()
        .start_with::<WidgetFlow>(
            &mut tx,
            "W-1",
            &json!({}),
            StartOptions {
                deadline: Some(deadline),
            },
        )
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert!(jobs(&env).await.is_empty());
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs.workflow_run")
        .fetch_one(env.test.admin())
        .await
        .unwrap();
    let widgets: i64 = sqlx::query_scalar("SELECT count(*) FROM fx_widgets.widget")
        .fetch_one(env.test.admin())
        .await
        .unwrap();
    assert_eq!((runs, widgets), (0, 0));
}

#[tokio::test]
async fn another_schema_and_unregistered_workflow_are_invalid_without_aborting_the_caller() {
    let env = setup().await;
    let mut tx = Tx::begin(&env.db, GADGETS, &env.cx).await.unwrap();
    let error = env
        .jobs
        .workflows()
        .start::<WidgetFlow>(&mut tx, "W-1", &json!({}))
        .await
        .unwrap_err();
    assert!(matches!(error, JobsError::Invalid(_)), "{error}");
    tx.commit().await.unwrap();
    let unregistered = Jobs::builder(env.clock.clone()).build().unwrap();
    let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    let error = unregistered
        .workflows()
        .start::<WidgetFlow>(&mut tx, "W-1", &json!({}))
        .await
        .unwrap_err();
    assert!(matches!(error, JobsError::Invalid(_)), "{error}");
    tx.commit().await.unwrap();
    assert!(jobs(&env).await.is_empty());
}

#[tokio::test]
async fn a_different_type_sharing_the_kind_is_not_a_registered_workflow() {
    struct Other;
    impl Definition for Other {}
    let env = setup().await;
    let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    let error = env
        .jobs
        .workflows()
        .start::<Fixture<Other>>(&mut tx, "W-1", &json!({}))
        .await
        .unwrap_err();
    assert!(matches!(error, JobsError::Invalid(_)), "{error}");
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn serialized_data_limit_is_in_bytes_and_accepts_exactly_64_kib() {
    let env = setup().await;
    let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    let too_large = json!("é".repeat(32 * 1024));
    let error = env
        .jobs
        .workflows()
        .start::<WidgetFlow>(&mut tx, "W-1", &too_large)
        .await
        .unwrap_err();
    assert!(matches!(error, JobsError::Invalid(_)), "{error}");
    assert!(!error.to_string().contains('é'));
    let at_limit = json!("a".repeat(64 * 1024 - 2));
    let run = env
        .jobs
        .workflows()
        .start::<WidgetFlow>(&mut tx, "W-1", &at_limit)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(row(&env, run).await["data"], at_limit);
    assert_eq!(jobs(&env).await.len(), 1);
}

#[tokio::test]
async fn start_with_stores_and_schedules_the_deadline_in_the_caller_transaction() {
    let env = setup().await;
    let deadline =
        Timestamp::from_jiff(env.clock.now().as_jiff() + jiff::SignedDuration::from_mins(10));
    let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    let run = env
        .jobs
        .workflows()
        .start_with::<WidgetFlow>(
            &mut tx,
            "W-1",
            &json!({}),
            StartOptions {
                deadline: Some(deadline),
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let run_row = row(&env, run).await;
    assert_eq!(
        run_row["deadline"]
            .as_str()
            .unwrap()
            .parse::<Timestamp>()
            .unwrap(),
        deadline
    );
    let stored = jobs(&env).await;
    assert_eq!(stored.len(), 2);
    let timer = stored
        .iter()
        .find(|j| j["kind"] == "jobs.workflow_deadline")
        .unwrap();
    let first = stored
        .iter()
        .find(|j| j["kind"] == WidgetFlow::KIND)
        .unwrap();
    assert_eq!(run_row["current_job_id"], first["id"]);
    assert_eq!(timer["args"], json!({"run_id": run}));
    assert_eq!(timer["workflow_run_id"], json!(run));
    assert!(timer["step"].is_null());
    assert_eq!(timer["queue"], "default");
    assert_eq!(timer["max_attempts"], 20);
    assert_eq!(
        timer["run_at"]
            .as_str()
            .unwrap()
            .parse::<Timestamp>()
            .unwrap(),
        deadline
    );
    assert_eq!(
        timer["actor"],
        json!(wrapt_core::Ctx::system("workflows", env.clock.clone()).actor())
    );
    assert_eq!(first["actor"], run_row["actor"]);
    assert_eq!(timer["correlation_id"], run_row["correlation_id"]);
}

#[tokio::test]
async fn start_uses_an_erased_registration_and_default_options() {
    let mut env = setup().await;
    env.jobs = Jobs::builder(env.clock.clone())
        .workflow_registration(WorkflowRegistration::new(Arc::new(WidgetFlow::new())))
        .build()
        .unwrap();
    let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    let run = env
        .jobs
        .workflows()
        .start_with::<WidgetFlow>(&mut tx, "W-1", &json!({}), StartOptions::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(row(&env, run).await["deadline"].is_null());
    assert_eq!(jobs(&env).await.len(), 1);
}
