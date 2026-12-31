//! SV9 T4.5: workflow factories, shared job-kind collision reporting and startup grants.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::{Value, json};
use support::{Adapter, GADGETS, WIDGETS, app_pool, app_with, config};
use wrapt_app::{AppBuilder, BuildError, Overrides, ProcessRole, build_with};
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_db::Tx;
use wrapt_jobs::{
    Generation, JobCtx, JobError, JobHandler, JobSpec, Next, RunState, StepCx, StepError, Workflow,
    WorkflowRegistration,
};
use wrapt_testkit::TestDb;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

trait Definition: Send + Sync + 'static {
    const KIND: &'static str;
}
struct Tasks;
impl Definition for Tasks {
    const KIND: &'static str = "tasks.workflow";
}
struct PlatformCollision;
impl Definition for PlatformCollision {
    const KIND: &'static str = "jobs.purge";
}

struct Flow<D> {
    clock: Arc<dyn Clock>,
    calls: Arc<AtomicUsize>,
    definition: PhantomData<D>,
}

impl<D> Flow<D> {
    fn new(clock: Arc<dyn Clock>, calls: Arc<AtomicUsize>) -> Self {
        Self {
            clock,
            calls,
            definition: PhantomData,
        }
    }
}

impl<D: Definition> Workflow for Flow<D> {
    const KIND: &'static str = D::KIND;
    const VERSION: u32 = 1;
    const SCHEMA: wrapt_db::Schema = wrapt_loops::SCHEMA;
    const START: &'static str = "prepare";
    const STEPS: &'static [&'static str] = &["prepare", "finish"];
    const TIMEOUT: Duration = Duration::from_secs(30);
    type Data = Value;
    fn queue(&self, _: &str) -> &'static str {
        "default"
    }
    fn step<'a>(
        &'a self,
        step: &'a str,
        cx: &'a mut StepCx<Value>,
    ) -> BoxFuture<'a, Result<Next, StepError>> {
        Box::pin(async move {
            assert_eq!(cx.ctx().now(), self.clock.now());
            let role: String = sqlx::query_scalar("SELECT current_user::text")
                .fetch_one(&mut **cx.tx().await?)
                .await
                .map_err(|_| StepError::retryable("could not read workflow role"))?;
            assert_eq!(role, wrapt_loops::SCHEMA.role());
            self.calls.fetch_add(1, Ordering::SeqCst);
            cx.data_mut()[step] = json!(cx.seq());
            Ok(if step == "prepare" {
                Next::Goto("finish")
            } else {
                Next::Complete
            })
        })
    }
}

#[tokio::test]
async fn workflow_factory_composes_platform_handles_runs_two_steps_and_passes_startup_grants() {
    let calls = Arc::new(AtomicUsize::new(0));
    let factories = Arc::new(AtomicUsize::new(0));
    let (step_calls, factory_calls) = (calls.clone(), factories.clone());
    let t = app_with(vec![Box::new(move |app| {
        app.workflow_with(move |platform| {
            factory_calls.fetch_add(1, Ordering::SeqCst);
            WorkflowRegistration::new(Arc::new(Flow::<Tasks>::new(
                platform.clock.clone(),
                step_calls,
            )))
        });
    })])
    .await;
    assert_eq!(factories.load(Ordering::SeqCst), 1);
    assert!(t.app.jobs.kind(Flow::<Tasks>::KIND).is_some());
    let cx = Ctx::system("workflow.composition", t.clock.clone());
    t.app
        .jobs
        .sync(&t.app.platform.db, &cx, Generation(1))
        .await
        .unwrap();
    t.app
        .jobs
        .check_database(&t.app.platform.db, &t.app.job_enqueuer_schemas())
        .await
        .unwrap();
    t.app.startup_checks(None).await.unwrap();
    let mut tx = Tx::begin(&t.app.platform.db, wrapt_loops::SCHEMA, &cx)
        .await
        .unwrap();
    let run = t
        .app
        .jobs
        .workflows()
        .start::<Flow<Tasks>>(&mut tx, "T-42", &json!({}))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let report = drain_until_idle(
        &t.app.jobs,
        &t.app.platform.db,
        DrainOptions::new().with_clock(t.clock.clone()),
    )
    .await
    .unwrap();
    assert_eq!(
        (report.completed, report.retried, report.discarded),
        (2, 0, 0)
    );
    assert!(report.pending.is_empty(), "{report:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let view = t
        .app
        .jobs
        .workflows()
        .get(&t.app.platform.db, &cx, run)
        .await
        .unwrap();
    assert_eq!(view.run.state, RunState::Completed);
    assert_eq!(view.run.data, json!({"prepare":1,"finish":2}));
    assert_eq!(view.steps.len(), 2);
}

fn registration<D: Definition>() -> WorkflowRegistration {
    WorkflowRegistration::new(Arc::new(Flow::<D>::new(
        wrapt_testkit::manual_clock(),
        Arc::new(AtomicUsize::new(0)),
    )))
}

fn owner(app: &mut AppBuilder, widgets: bool) {
    if widgets {
        app.module("widgets", WIDGETS)
            .migrations(wrapt_fixture_widgets::migrator_spec());
    } else {
        app.module("gadgets", GADGETS)
            .migrations(wrapt_fixture_gadgets::migrator_spec());
    }
}

struct Noop;
impl JobHandler for Noop {
    fn run<'a>(&'a self, _: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async { Ok(()) })
    }
}

async fn failure(extra: Vec<Adapter>) -> String {
    let test = TestDb::new().await.unwrap();
    let error = build_with(
        config(&test, &[]),
        ProcessRole::Worker,
        Overrides {
            db: Some(app_pool(&test).await),
            extra,
            ..Default::default()
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(error, BuildError::Registration { .. }), "{error}");
    error.to_string()
}

#[tokio::test]
async fn workflow_and_job_kind_collision_names_both_registrants() {
    let text = failure(vec![
        Box::new(|app| {
            owner(app, true);
            app.workflow(registration::<Tasks>());
        }),
        Box::new(|app| {
            owner(app, false);
            app.job_kind_with(|_| {
                (
                    JobSpec {
                        kind: Tasks::KIND,
                        queue: "default",
                        max_attempts: 1,
                        timeout: Duration::from_secs(30),
                        critical: false,
                    },
                    Arc::new(Noop),
                )
            });
        }),
    ])
    .await;
    assert!(
        text.contains(Tasks::KIND) && text.contains("`widgets`") && text.contains("`gadgets`"),
        "{text}"
    );
}

#[tokio::test]
async fn duplicate_workflows_name_both_registrants() {
    let text = failure(vec![
        Box::new(|app| {
            owner(app, true);
            app.workflow_with(|_| registration::<Tasks>());
        }),
        Box::new(|app| {
            owner(app, false);
            app.workflow(registration::<Tasks>());
        }),
    ])
    .await;
    assert!(
        text.contains(Tasks::KIND) && text.contains("`widgets`") && text.contains("`gadgets`"),
        "{text}"
    );
}

#[tokio::test]
async fn workflow_collision_with_a_platform_job_names_the_platform_and_module() {
    let text = failure(vec![Box::new(|app| {
        owner(app, true);
        app.workflow(registration::<PlatformCollision>());
    })])
    .await;
    assert!(
        text.contains(PlatformCollision::KIND)
            && text.contains("`platform`")
            && text.contains("`widgets`"),
        "{text}"
    );
}
