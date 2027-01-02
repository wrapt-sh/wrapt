//! What happens without a person waiting: jobs and events.

use std::time::Duration;

use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::error::HasErrorCode as _;
use wrapt_events::{Event, EventHandler, HandlerCtx, HandlerError};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec};

use crate::MODULE;
use crate::counters::{Counters, CountersError};

/// Adds to a counter.
pub(crate) const ADD: JobSpec = JobSpec {
    kind: "counters.add",
    queue: MODULE,
    max_attempts: 5,
    timeout: Duration::from_secs(30),
    critical: false,
};

/// Forgets old events and tidies the notes. It also runs while the plugin is off or removed.
pub(crate) const TIDY: JobSpec = JobSpec {
    kind: "counters.tidy",
    ..ADD
};

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct AddArgs {
    pub counter_id: Uuid,
    pub amount: i64,
}

/// Whether another attempt can work: what is wrong with the request itself stays wrong.
fn heals(error: &CountersError) -> bool {
    error.error_code().status() >= 500
}

fn failed(error: &CountersError) -> JobError {
    if heals(error) {
        JobError::retryable(error.to_string())
    } else {
        JobError::permanent("refused", error.to_string())
    }
}

pub(crate) struct Add(pub Counters);

impl JobHandler for Add {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: AddArgs = job.args()?;
            self.0
                .add(job.cx(), job.job_id().as_uuid(), &args)
                .await
                .map_err(|e| failed(&e))
        })
    }
}

pub(crate) struct Tidy(pub Counters);

impl JobHandler for Tidy {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            self.0.tidy(job.cx()).await.map_err(|e| failed(&e))?;
            let folded = self.0.fold_notes().await;
            folded.map_err(|e| JobError::retryable(e.to_string()))
        })
    }
}

/// Gives every new project a counter.
pub(crate) struct NewProjects(pub Counters);

impl EventHandler for NewProjects {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        #[derive(Deserialize)]
        struct Created {
            project_id: Uuid,
            slug: String,
        }
        Box::pin(async move {
            // The event of another module: it arrives as it was stored, and is known in the
            // version that `reads_event` names.
            if !event.known {
                return Err(HandlerError::unsupported(
                    "a project event of another version",
                ));
            }
            let created = Created::deserialize(&event.payload)
                .map_err(|e| HandlerError::permanent(e.to_string()))?;
            self.0
                .for_project(
                    cx.ctx(),
                    cx.consumer(),
                    event.id,
                    created.project_id,
                    &format!("Count of {}", created.slug),
                )
                .await
                .map_err(|e| {
                    if heals(&e) {
                        HandlerError::retryable(e.to_string())
                    } else {
                        HandlerError::permanent(e.to_string())
                    }
                })
        })
    }
}
