//! The jobs and the consumer of change attribution (plan DT6 D3, D8): the hourly app-version
//! source, the daily campaign source, the daily readout refresh, and the consumer that turns done
//! tasks into release annotations. Jobs skip a missed or overlapping run (a singleton per kind)
//! and do nothing while the module is off.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_events::{
    ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError, dedupe,
};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_plugins_api::Optional;
use wrapt_tasks_api::{TaskStatusChangedV1, TasksService};

use super::sources::read_task;
use crate::SCHEMA;
use crate::service::{AnalyticsDeps, Service, service};

/// The hourly app-version source.
pub const APP_VERSION_KIND: &str = "analytics.annotations_app_version";
/// The daily campaign source.
pub const CAMPAIGNS_KIND: &str = "analytics.annotations_campaigns";
/// The daily readout refresh.
pub const IMPACT_REFRESH_KIND: &str = "analytics.impact_refresh";
/// The consumer of done tasks.
pub const TASKS_CONSUMER: &str = "analytics.annotations_tasks";

const VISIBILITY_EVENT: &str = "tasks.task.visibility_changed";

const TASK_EVENTS: &[&str] = &[
    "tasks.task.status_changed",
    "tasks.code_link.state_changed",
    VISIBILITY_EVENT,
];

/// The handles the attribution sources need: the analytics ones and the Tasks service.
#[derive(Clone)]
pub struct AttributionDeps {
    /// The analytics handles.
    pub base: AnalyticsDeps,
    /// Tasks, read as the system (C1). Optional (ADR-0115, PL7): `None` while Tasks is not
    /// enabled; the Tasks-fed sources are then skipped, with a log line, never failed.
    pub tasks: Optional<dyn TasksService>,
    /// The project registry's directory: the automatic annotations these sources write get their
    /// project (ADR-0112 decision 4). Without one the rows carry none, as before projects.
    pub projects: Option<Arc<dyn wrapt_projects_api::ProjectDirectory>>,
}

impl AttributionDeps {
    /// The service the sources write through, with the project directory when there is one.
    fn service(&self) -> Service {
        let service = service(self.base.clone());
        match &self.projects {
            Some(directory) => service.with_projects(directory.clone()),
            None => service,
        }
    }
}

/// A cell the app adapter fills once its services exist; the consumer retries until then.
#[derive(Clone, Default)]
pub struct LateAttribution(Arc<OnceLock<(Service, Optional<dyn TasksService>)>>);

impl LateAttribution {
    /// An empty cell, safe to give to the consumer before the app exists.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Installs the handles once; the first value wins.
    pub fn set(&self, deps: &AttributionDeps) -> bool {
        self.0.set((deps.service(), deps.tasks.clone())).is_ok()
    }
}

fn spec(kind: &'static str) -> JobSpec {
    JobSpec {
        kind,
        queue: "maintenance",
        max_attempts: 1,
        timeout: Duration::from_secs(10 * 60),
        critical: false,
    }
}

fn schedule(kind: &'static str, cron: &'static str) -> StaticSchedule {
    StaticSchedule {
        name: kind,
        cron,
        timezone: "UTC",
        kind,
        args: json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

/// Hourly at minute 12.
#[must_use]
pub fn app_version_schedule() -> StaticSchedule {
    schedule(APP_VERSION_KIND, "12 * * * *")
}

/// Daily at 00:30 UTC.
#[must_use]
pub fn campaigns_schedule() -> StaticSchedule {
    schedule(CAMPAIGNS_KIND, "30 0 * * *")
}

/// Daily at 03:00 UTC.
#[must_use]
pub fn impact_refresh_schedule() -> StaticSchedule {
    schedule(IMPACT_REFRESH_KIND, "0 3 * * *")
}

enum Which {
    AppVersion,
    Campaigns,
    Refresh,
}

struct Job {
    which: Which,
    service: Service,
    tasks: Option<Optional<dyn TasksService>>,
}

impl JobHandler for Job {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system("analytics", self.service.deps.clock.clone());
            if !self.service.on(&cx) {
                return Ok(());
            }
            let work = async {
                match self.which {
                    Which::AppVersion => self.service.run_app_versions(&cx).await.map(|r| {
                        tracing::debug!(?r, "app-version annotations pass");
                        true
                    }),
                    Which::Campaigns => match self.tasks.as_ref().map(Optional::get) {
                        Some(Some(tasks)) => self
                            .service
                            .run_campaigns(&cx, tasks.as_ref())
                            .await
                            .map(|n| {
                                tracing::debug!(created = n, "campaign annotations pass");
                                true
                            }),
                        // Without Tasks the campaign source has nothing to read: skipped, and
                        // the next run (the schedule) takes it up after Tasks is enabled.
                        Some(None) => {
                            tracing::info!("campaign annotations skipped: Tasks is not enabled");
                            Ok(true)
                        }
                        None => Ok(true),
                    },
                    Which::Refresh => self.service.run_impact_refresh(&cx).await.map(|r| {
                        tracing::debug!(?r, "impact refresh pass");
                        r.failed == 0
                    }),
                }
            };
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = work => match result {
                    Ok(true) => Ok(()),
                    Ok(false) => Err(JobError::retryable("some readouts could not be refreshed")),
                    Err(error) => {
                        tracing::error!(%error, "an attribution job failed");
                        Err(JobError::retryable("the attribution job failed"))
                    }
                },
            }
        })
    }
}

/// `analytics.annotations_app_version`; also installs the handles of the consumer.
#[must_use]
pub fn app_version_job(
    deps: &AttributionDeps,
    late: &LateAttribution,
) -> (JobSpec, Arc<dyn JobHandler>) {
    late.set(deps);
    (
        spec(APP_VERSION_KIND),
        Arc::new(Job {
            which: Which::AppVersion,
            service: deps.service(),
            tasks: None,
        }),
    )
}

/// `analytics.annotations_campaigns`.
#[must_use]
pub fn campaigns_job(deps: &AttributionDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        spec(CAMPAIGNS_KIND),
        Arc::new(Job {
            which: Which::Campaigns,
            service: deps.service(),
            tasks: Some(deps.tasks.clone()),
        }),
    )
}

/// `analytics.impact_refresh`.
#[must_use]
pub fn impact_refresh_job(base: AnalyticsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        spec(IMPACT_REFRESH_KIND),
        Arc::new(Job {
            which: Which::Refresh,
            service: service(base),
            tasks: None,
        }),
    )
}

// -- the consumer -----------------------------------------------------------------------------

/// `analytics.annotations_tasks`: a task moved to done, or its code link moved to `merged`, may
/// mark a release; a visibility change retitles the task's annotation entities. It reads the task as the system (the event carries only changes), so the
/// order of the two events does not matter, and it records the event it handled in the
/// transaction that writes the annotation.
#[must_use]
pub fn tasks_consumer(late: LateAttribution) -> ConsumerSpec {
    ConsumerSpec::new(
        TASKS_CONSUMER,
        EventFilter::Types(TASK_EVENTS.to_vec()),
        Arc::new(Tasks(late)),
    )
}

struct Tasks(LateAttribution);

fn retryable<T>(_: T) -> HandlerError {
    HandlerError::retryable("the release annotation could not be written right now")
}

/// The purge fence: while it is set the event is deferred (the consumer keeps its cursor), so the
/// purge never races an annotation write.
async fn fenced(tx: &mut Tx) -> Result<(), HandlerError> {
    match crate::fence::is_set(tx).await {
        Ok(false) => Ok(()),
        Ok(true) => Err(HandlerError::defer("the analytics purge is running")),
        Err(e) => Err(retryable(e)),
    }
}

/// Whether a status event says that a pull request merged.
fn merged_cause(event: &Event) -> bool {
    event.event_type == "tasks.task.status_changed"
        && serde_json::from_value::<TaskStatusChangedV1>(event.payload.clone())
            .ok()
            .and_then(|p| p.cause)
            .is_some_and(|c| c.event == "merged")
}

impl EventHandler for Tasks {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the task event version is unknown",
                ));
            }
            let (service, tasks) = self
                .0
                .0
                .get()
                .ok_or_else(|| HandlerError::retryable("analytics is not wired yet"))?;
            let system = Ctx::system(TASKS_CONSUMER, service.deps.clock.clone());
            if event.event_type == VISIBILITY_EVENT {
                // The graph title of the task's annotations follows its visibility; the task is
                // not read through Tasks, the graph answers who may see it now.
                let mut tx = Tx::begin(cx.db(), SCHEMA, &system)
                    .await
                    .map_err(retryable)?;
                fenced(&mut tx).await?;
                if !dedupe(&mut tx, cx.consumer(), event.id)
                    .await
                    .map_err(retryable)?
                {
                    tx.commit().await.map_err(retryable)?;
                    return Ok(());
                }
                service
                    .retitle_for_task(&mut tx, event.subject.id)
                    .await
                    .map_err(retryable)?;
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            // The composition holds this consumer while Tasks is not enabled (its cursor stays);
            // this is only the race of a disable between the two checks.
            let tasks = tasks.get().ok_or_else(|| {
                HandlerError::retryable("the tasks module is not enabled right now")
            })?;
            let task = read_task(
                tasks.as_ref(),
                &system,
                &event.subject.reference.to_string(),
            )
            .await
            .map_err(|_| HandlerError::retryable("the task could not be read right now"))?;
            let mut tx = Tx::begin(cx.db(), SCHEMA, &system)
                .await
                .map_err(retryable)?;
            fenced(&mut tx).await?;
            if !dedupe(&mut tx, cx.consumer(), event.id)
                .await
                .map_err(retryable)?
            {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            let created = match &task {
                Some((task, merged_link)) => service
                    .apply_done_task(&mut tx, &system, task, merged_cause(event), *merged_link)
                    .await
                    .map_err(retryable)?,
                None => false,
            };
            tx.commit().await.map_err(retryable)?;
            tracing::debug!(created, "analytics task annotation pass");
            Ok(())
        })
    }
}
