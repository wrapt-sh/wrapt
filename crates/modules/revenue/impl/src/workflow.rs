//! The `revenue.build` workflow (plan DT7c D12, D13; ADR-0007).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_db::Tx;
use wrapt_jobs::{LateJobs, Next, StepCx, StepError, Workflow, WorkflowRegistration};
use wrapt_revenue_api::{BuildFailedV1, BuildKind, RevenueError, TestsFailedV1};

use crate::builds::{BuildStarter, QueuedBuild};
use crate::events::emit;
use crate::publish::{PublishFaults, PublishTarget, Publisher};
use crate::runner::{
    DbtCommand, DbtInvocation, RunSummary, RunnerError, RunnerHandle, RunnerState,
    isolation_settings, parse_run_results,
};
use crate::{RevenueDeps, SCHEMA};

/// The workflow kind.
pub const BUILD_KIND: &str = "revenue.build";

/// Which dbt invocation of the run is in flight.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// `dbt run` (incremental and manual builds) or `dbt build` (nightly).
    #[default]
    Run,
    /// `dbt test --select tag:critical`.
    Test,
}

/// Why the run is going to fail, carried to the `fail` step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    /// `runner_unavailable`, `dbt_run_failed`, `tests_failed`, `publish_failed` or `timeout`.
    pub code: String,
    /// A short summary, never customer data.
    pub summary: String,
    /// Names of the failed tests (the first 20).
    #[serde(default)]
    pub failed_tests: Vec<String>,
}

/// The durable state of one build run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildData {
    /// The build row.
    pub build_id: Uuid,
    /// Build number.
    pub number: i64,
    /// The build database.
    pub database: String,
    /// `incremental`, `nightly` or `manual`.
    pub kind: String,
    /// The cutoff of the raw inputs.
    pub data_through: Timestamp,
    /// The reporting time zone of the session.
    pub timezone: String,
    /// The invocation in flight.
    #[serde(default)]
    pub phase: Phase,
    /// The runner's handle of the invocation in flight.
    #[serde(default)]
    pub handle: Option<String>,
    /// How often the runner lost an invocation of this build.
    #[serde(default)]
    pub lost: u32,
    /// When the run started (the 45-minute timeout counts from here).
    #[serde(default)]
    pub started_at: Option<Timestamp>,
    /// Set by the step that gives up; read by `fail`.
    #[serde(default)]
    pub failure: Option<Failure>,
}

/// What runs after a build is published (D14): the movement ledger and customer state. The
/// default does nothing; group G implements it.
#[async_trait]
pub trait AfterPublish: Send + Sync {
    /// Called once a build is current. A failure is retried; the build stays published.
    ///
    /// # Errors
    /// Any error makes the step retry.
    async fn run(&self, deps: &RevenueDeps, build: &PublishTarget) -> Result<(), RevenueError>;
}

/// The default [`AfterPublish`]: nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoAfterPublish;

#[async_trait]
impl AfterPublish for NoAfterPublish {
    async fn run(&self, _deps: &RevenueDeps, _build: &PublishTarget) -> Result<(), RevenueError> {
        Ok(())
    }
}

/// Builds one queued build.
pub struct BuildWorkflow {
    deps: RevenueDeps,
    after: Arc<dyn AfterPublish>,
    faults: Option<Arc<dyn PublishFaults>>,
}

impl Workflow for BuildWorkflow {
    const KIND: &'static str = BUILD_KIND;
    const VERSION: u32 = 1;
    const SCHEMA: wrapt_db::Schema = SCHEMA;
    const START: &'static str = "start";
    const STEPS: &'static [&'static str] =
        &["start", "poll", "test", "publish", "after_publish", "fail"];
    const TIMEOUT: Duration = Duration::from_secs(10 * 60);
    const MAX_ATTEMPTS: u32 = 5;

    type Data = BuildData;

    fn queue(&self, _step: &str) -> &'static str {
        "sync"
    }

    fn step<'a>(
        &'a self,
        step: &'a str,
        cx: &'a mut StepCx<Self::Data>,
    ) -> BoxFuture<'a, Result<Next, StepError>> {
        Box::pin(async move {
            match step {
                "start" => self.start(cx).await,
                "poll" => self.poll(cx).await,
                "test" => self.test(cx).await,
                "publish" => self.publish(cx).await,
                "after_publish" => self.after_publish(cx).await,
                "fail" => self.fail(cx).await,
                other => Err(StepError::permanent(
                    "unknown_step",
                    format!("no step {other}"),
                )),
            }
        })
    }
}

/// How long the poll step sleeps while dbt runs.
const POLL_EVERY: jiff::SignedDuration = jiff::SignedDuration::from_secs(15);
/// The whole run, from the runner's start (D12).
const BUILD_TIMEOUT: jiff::SignedDuration = jiff::SignedDuration::from_mins(45);
/// Attempts at starting the runner before the build fails with `runner_unavailable`.
const START_ATTEMPTS: u32 = 3;
/// Invocations a build may lose and start again. A runner that restarts once is normal (an
/// upgrade, a reboot); one that keeps losing them is broken.
const MAX_LOST: u32 = 2;
/// The failure of a build whose runner did not work. The data is as good as before, so it stays
/// due (see [`BuildWorkflow::fail`]).
const RUNNER_UNAVAILABLE: &str = "runner_unavailable";
/// The tests the incremental build runs after `dbt run`.
const CRITICAL: &str = "tag:critical";
/// The nightly build skips the fixtures that only real data can meet.
const REAL_DATA: &str = "tag:real_data";

fn transient(error: impl std::fmt::Display) -> StepError {
    tracing::error!(error = %error, "revenue build step store error");
    StepError::retryable("the revenue store is unavailable")
}

fn later(now: Timestamp, by: jiff::SignedDuration) -> Timestamp {
    Timestamp::from_jiff(now.as_jiff().checked_add(by).unwrap_or(now.as_jiff()))
}

fn give_up(cx: &mut StepCx<BuildData>, code: &str, summary: impl Into<String>) -> Next {
    cx.data_mut().failure = Some(Failure {
        code: code.to_owned(),
        summary: summary.into(),
        failed_tests: Vec::new(),
    });
    Next::Goto("fail")
}

impl BuildWorkflow {
    fn service(&self) -> crate::Service {
        crate::service(self.deps.clone())
    }

    fn publisher(&self) -> Publisher {
        let publisher = Publisher::new(self.deps.clone());
        match &self.faults {
            Some(faults) => publisher.with_faults(faults.clone()),
            None => publisher,
        }
    }

    /// Sets the build's status when it is one of `from`.
    async fn set_status(
        &self,
        cx: &StepCx<BuildData>,
        status: &str,
        from: &[&str],
    ) -> Result<(), StepError> {
        let mut tx = self.service().begin_w(cx.ctx()).await.map_err(transient)?;
        sqlx::query("UPDATE revenue.build SET status = $2 WHERE id = $1 AND status = ANY($3)")
            .bind(cx.data().build_id)
            .bind(status)
            .bind(from)
            .execute(&mut *tx)
            .await
            .map_err(transient)?;
        tx.commit().await.map_err(transient)
    }

    fn invocation(data: &BuildData, command: DbtCommand) -> DbtInvocation {
        DbtInvocation {
            build_db: data.database.clone(),
            command,
            vars: BTreeMap::from([(
                "raw_cutoff".to_owned(),
                data.data_through
                    .as_jiff()
                    .strftime("%Y-%m-%d %H:%M:%S")
                    .to_string(),
            )]),
            timezone: data.timezone.clone(),
            settings: isolation_settings(),
        }
    }

    /// What dbt does in `phase` of this kind of build.
    fn command(data: &BuildData, phase: Phase) -> DbtCommand {
        match phase {
            Phase::Test => DbtCommand::Test {
                select: CRITICAL.to_owned(),
            },
            Phase::Run if data.kind == BuildKind::Nightly.as_str() => DbtCommand::Build {
                exclude: REAL_DATA.to_owned(),
            },
            Phase::Run => DbtCommand::Run,
        }
    }

    /// Starts the invocation of `phase` and sleeps until the first poll.
    async fn begin_invocation(
        &self,
        cx: &mut StepCx<BuildData>,
        phase: Phase,
    ) -> Result<Next, StepError> {
        let invocation = Self::invocation(cx.data(), Self::command(cx.data(), phase));
        match self.deps.runner.start(invocation).await {
            Ok(handle) => {
                let data = cx.data_mut();
                data.handle = Some(handle.0);
                data.phase = phase;
                Ok(Next::Sleep {
                    until: later(cx.ctx().now(), POLL_EVERY),
                    then: "poll",
                })
            }
            Err(RunnerError::Unavailable) => Ok(give_up(
                cx,
                RUNNER_UNAVAILABLE,
                "no dbt runner is configured",
            )),
            Err(error @ (RunnerError::Failed(_) | RunnerError::Lost)) => {
                tracing::warn!(
                    attempt = cx.attempt(),
                    %error,
                    "the dbt runner could not start"
                );
                if cx.attempt() < START_ATTEMPTS {
                    Err(StepError::retryable("the dbt runner could not start"))
                } else {
                    Ok(give_up(
                        cx,
                        RUNNER_UNAVAILABLE,
                        "the dbt runner could not start the build",
                    ))
                }
            }
        }
    }

    async fn start(&self, cx: &mut StepCx<BuildData>) -> Result<Next, StepError> {
        let now = cx.ctx().now();
        // The cutoff dbt receives has whole seconds; the build records exactly that.
        let cutoff = Timestamp::from_jiff(
            jiff::Timestamp::from_second(cx.data().data_through.as_jiff().as_second())
                .map_err(transient)?,
        );
        {
            let data = cx.data_mut();
            data.data_through = cutoff;
            data.started_at.get_or_insert(now);
        }
        let started = cx.data().started_at.unwrap_or(now);
        let mut tx = self.service().begin_w(cx.ctx()).await.map_err(transient)?;
        sqlx::query(
            "UPDATE revenue.build SET status = 'running', started_at = COALESCE(started_at, $2), data_through = $3
             WHERE id = $1 AND status IN ('queued', 'running')",
        )
        .bind(cx.data().build_id)
        .bind(started)
        .bind(cutoff)
        .execute(&mut *tx)
        .await
        .map_err(transient)?;
        tx.commit().await.map_err(transient)?;
        self.begin_invocation(cx, Phase::Run).await
    }

    async fn test(&self, cx: &mut StepCx<BuildData>) -> Result<Next, StepError> {
        self.set_status(cx, "testing", &["running", "testing"])
            .await?;
        self.begin_invocation(cx, Phase::Test).await
    }

    async fn poll(&self, cx: &mut StepCx<BuildData>) -> Result<Next, StepError> {
        let Some(name) = cx.data().handle.clone() else {
            return Ok(give_up(
                cx,
                RUNNER_UNAVAILABLE,
                "the build lost its dbt invocation",
            ));
        };
        let handle = RunnerHandle(name);
        let now = cx.ctx().now();
        match self.deps.runner.poll(&handle).await {
            // The runner restarted. dbt replaces what the broken run left in the build database,
            // so the same phase starts again; the timeout still counts from the first start.
            Err(RunnerError::Lost) => {
                let data = cx.data_mut();
                data.lost += 1;
                let (lost, phase, number) = (data.lost, data.phase, data.number);
                tracing::warn!(build = number, lost, "the dbt runner lost the invocation");
                if lost > MAX_LOST {
                    cx.data_mut().handle = None;
                    return Ok(give_up(
                        cx,
                        RUNNER_UNAVAILABLE,
                        "the dbt runner kept losing the build",
                    ));
                }
                self.begin_invocation(cx, phase).await
            }
            Err(error) => {
                tracing::warn!(attempt = cx.attempt(), %error, "polling dbt failed");
                if cx.attempt() < 5 {
                    Err(StepError::retryable("polling dbt failed"))
                } else {
                    self.release(&handle).await;
                    cx.data_mut().handle = None;
                    Ok(give_up(
                        cx,
                        RUNNER_UNAVAILABLE,
                        "the dbt runner stopped answering",
                    ))
                }
            }
            Ok(RunnerState::Running) => {
                let started = cx.data().started_at.unwrap_or(now);
                if now.as_jiff().duration_since(started.as_jiff()) > BUILD_TIMEOUT {
                    self.release(&handle).await;
                    cx.data_mut().handle = None;
                    Ok(give_up(
                        cx,
                        "timeout",
                        "the build ran longer than 45 minutes",
                    ))
                } else {
                    Ok(Next::Sleep {
                        until: later(now, POLL_EVERY),
                        then: "poll",
                    })
                }
            }
            Ok(RunnerState::Exited { code }) => self.finished(cx, &handle, code).await,
        }
    }

    async fn release(&self, handle: &RunnerHandle) {
        if let Err(error) = self.deps.runner.cleanup(handle).await {
            tracing::warn!(%error, "the dbt runner could not remove an invocation");
        }
    }

    /// Reads the results of a finished invocation, archives them, records the counts and decides.
    async fn finished(
        &self,
        cx: &mut StepCx<BuildData>,
        handle: &RunnerHandle,
        code: i32,
    ) -> Result<Next, StepError> {
        let data = cx.data().clone();
        let artefacts = self.deps.runner.artefacts(handle).await;
        let summary = match &artefacts {
            Ok(a) => parse_run_results(&a.run_results).unwrap_or_else(|error| {
                tracing::warn!(%error, "run_results.json could not be read");
                RunSummary::default()
            }),
            Err(error) => {
                tracing::warn!(%error, "the dbt artefacts could not be read");
                RunSummary::default()
            }
        };
        let mut keys = serde_json::Map::new();
        if let Ok(a) = artefacts {
            let (manifest, results) = match data.phase {
                Phase::Run => (Some(a.manifest), ("run_results", a.run_results)),
                Phase::Test => (None, ("test_run_results", a.run_results)),
            };
            let mut files = Vec::new();
            if let Some(manifest) = manifest {
                files.push(("manifest", manifest));
            }
            files.push(results);
            for (name, bytes) in files {
                let key = format!("builds/{}/{name}.json", data.number);
                match self.deps.archive.put(&key, bytes).await {
                    Ok(()) => {
                        keys.insert(name.to_owned(), serde_json::Value::String(key));
                    }
                    Err(error) => tracing::warn!(%error, "a dbt artefact could not be archived"),
                }
            }
        }
        self.release(handle).await;
        cx.data_mut().handle = None;
        let nightly = data.kind == BuildKind::Nightly.as_str();
        let tests_counted = nightly || data.phase == Phase::Test;
        let models_counted = data.phase == Phase::Run;
        let mut tx = self.service().begin_w(cx.ctx()).await.map_err(transient)?;
        sqlx::query(
            "UPDATE revenue.build SET artefacts = artefacts || $2,
                 models_ok = CASE WHEN $3 THEN $4 ELSE models_ok END,
                 tests_passed = CASE WHEN $5 THEN $6 ELSE tests_passed END,
                 tests_failed = CASE WHEN $5 THEN $7 ELSE tests_failed END,
                 tests_warned = CASE WHEN $5 THEN $8 ELSE tests_warned END
             WHERE id = $1",
        )
        .bind(data.build_id)
        .bind(serde_json::Value::Object(keys))
        .bind(models_counted)
        .bind(summary.models_ok)
        .bind(tests_counted)
        .bind(summary.tests_passed)
        .bind(summary.tests_failed)
        .bind(summary.tests_warned)
        .execute(&mut *tx)
        .await
        .map_err(transient)?;
        tx.commit().await.map_err(transient)?;
        if tests_counted && summary.tests_failed > 0 {
            cx.data_mut().failure = Some(Failure {
                code: "tests_failed".to_owned(),
                summary: format!("{} test(s) failed", summary.tests_failed),
                failed_tests: summary.failed_tests.iter().take(20).cloned().collect(),
            });
            return Ok(Next::Goto("fail"));
        }
        if code != 0 {
            return Ok(give_up(
                cx,
                "dbt_run_failed",
                format!(
                    "dbt exited with code {code}; {} model(s) failed",
                    summary.models_failed
                ),
            ));
        }
        Ok(if nightly || data.phase == Phase::Test {
            Next::Goto("publish")
        } else {
            Next::Goto("test")
        })
    }

    async fn publish(&self, cx: &mut StepCx<BuildData>) -> Result<Next, StepError> {
        self.set_status(cx, "publishing", &["running", "testing", "publishing"])
            .await?;
        let publisher = self.publisher();
        let outcome = async {
            let target = publisher.target(cx.data().number).await?;
            publisher.publish(&target).await
        }
        .await;
        match outcome {
            Ok(()) => Ok(Next::Goto("after_publish")),
            Err(error) => {
                tracing::warn!(
                    attempt = cx.attempt(),
                    reason = error.reason(),
                    "publishing failed"
                );
                if cx.attempt() < Self::MAX_ATTEMPTS {
                    Err(StepError::retryable("publishing failed"))
                } else {
                    Ok(give_up(
                        cx,
                        "publish_failed",
                        "the build could not be published",
                    ))
                }
            }
        }
    }

    async fn after_publish(&self, cx: &mut StepCx<BuildData>) -> Result<Next, StepError> {
        let target = self
            .publisher()
            .target(cx.data().number)
            .await
            .map_err(transient)?;
        if let Err(error) = self.after.run(&self.deps, &target).await {
            if cx.attempt() < Self::MAX_ATTEMPTS {
                return Err(StepError::retryable("the after-publish step failed"));
            }
            // The build is published; the ledger catches up with the next build.
            tracing::error!(
                reason = error.reason(),
                build = target.number,
                "the after-publish step gave up"
            );
        }
        Ok(Next::Complete)
    }

    async fn fail(&self, cx: &mut StepCx<BuildData>) -> Result<Next, StepError> {
        let data = cx.data().clone();
        let failure = data.failure.clone().unwrap_or_else(|| Failure {
            code: "publish_failed".to_owned(),
            summary: "the build failed".to_owned(),
            failed_tests: Vec::new(),
        });
        let mut tx = self.service().begin_w(cx.ctx()).await.map_err(transient)?;
        let updated = sqlx::query(
            "UPDATE revenue.build SET status = 'failed', error_code = $2, error_summary = $3, finished_at = $4
             WHERE id = $1 AND status IN ('queued', 'running', 'testing', 'publishing')",
        )
        .bind(data.build_id)
        .bind(&failure.code)
        .bind(&failure.summary)
        .bind(cx.ctx().now())
        .execute(&mut *tx)
        .await
        .map_err(transient)?
        .rows_affected();
        if updated == 1 {
            emit(
                &self.deps.events,
                &mut tx,
                "revenue.build.failed",
                "build",
                &data.number.to_string(),
                data.build_id,
                &BuildFailedV1 {
                    build_id: data.build_id,
                    number: data.number,
                    error_code: failure.code.clone(),
                    error_summary: failure.summary.clone(),
                },
            )
            .await
            .map_err(transient)?;
            if failure.code == RUNNER_UNAVAILABLE {
                // The start took the data off the list. Without new data the next build would be
                // the nightly one.
                sqlx::query(
                    "UPDATE revenue.build_state SET dirty_since = COALESCE(dirty_since, $1) WHERE id = 1",
                )
                .bind(data.data_through)
                .execute(&mut *tx)
                .await
                .map_err(transient)?;
            }
            if failure.code == "tests_failed" {
                let tests_failed: i64 = sqlx::query_scalar(
                    "SELECT COALESCE(tests_failed, 0) FROM revenue.build WHERE id = $1",
                )
                .bind(data.build_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(transient)?;
                emit(
                    &self.deps.events,
                    &mut tx,
                    "revenue.tests.failed",
                    "build",
                    &data.number.to_string(),
                    data.build_id,
                    &TestsFailedV1 {
                        build_id: data.build_id,
                        number: data.number,
                        tests_failed: i32::try_from(tests_failed).unwrap_or(i32::MAX),
                        failed: failure.failed_tests.clone(),
                    },
                )
                .await
                .map_err(transient)?;
            }
        }
        tx.commit().await.map_err(transient)?;
        if let Some(name) = &data.handle {
            self.release(&RunnerHandle(name.clone())).await;
        }
        // A failure after the pointer moved is rolled back by a new pointer row (D13).
        self.publisher().reconcile().await.map_err(transient)?;
        Ok(Next::Complete)
    }
}

/// The registration of the workflow with no after-publish step.
#[must_use]
pub fn build_workflow(deps: RevenueDeps) -> WorkflowRegistration {
    build_workflow_with(deps, Arc::new(NoAfterPublish), None)
}

/// The registration with an after-publish step and, in tests, publish faults.
#[must_use]
pub fn build_workflow_with(
    deps: RevenueDeps,
    after: Arc<dyn AfterPublish>,
    faults: Option<Arc<dyn PublishFaults>>,
) -> WorkflowRegistration {
    WorkflowRegistration::new(Arc::new(BuildWorkflow {
        deps,
        after,
        faults,
    }))
}

/// Starts the workflow of a queued build inside the start transaction (the tick's
/// [`BuildStarter`]).
#[derive(Clone)]
pub struct WorkflowStarter {
    jobs: LateJobs,
}

impl WorkflowStarter {
    /// A starter over the jobs handle bound after composition.
    #[must_use]
    pub fn new(jobs: LateJobs) -> Self {
        Self { jobs }
    }
}

#[async_trait]
impl BuildStarter for WorkflowStarter {
    async fn start(&self, tx: &mut Tx, build: &QueuedBuild) -> Result<(), RevenueError> {
        let jobs = self.jobs.get().ok_or(RevenueError::Unavailable)?;
        let data = BuildData {
            build_id: build.id,
            number: build.number,
            database: build.database.clone(),
            kind: build.kind.as_str().to_owned(),
            data_through: build.data_through,
            timezone: build.reporting_timezone.clone(),
            phase: Phase::Run,
            handle: None,
            lost: 0,
            started_at: None,
            failure: None,
        };
        jobs.workflows()
            .start::<BuildWorkflow>(tx, &format!("revenue:build-{}", build.number), &data)
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "the revenue.build workflow could not be started");
                RevenueError::Unavailable
            })?;
        Ok(())
    }
}
