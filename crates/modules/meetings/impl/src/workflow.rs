//! The `meetings.process` workflow (plan D9; the platform allows no dots in step names, so
//! `insights.generate` is `insights_generate`): one run per processing generation of a meeting.
//! G3 defines the type, its step names and the transactional start; each step completes at once
//! until G4 fills it in.

use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_jobs::{Next, StepCx, StepError, Workflow, WorkflowRegistration};

use crate::deps::MeetingsDeps;
use crate::{SCHEMA, process};

/// The workflow kind.
pub const PROCESS_KIND: &str = "meetings.process";

/// The small durable state of a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessData {
    /// The meeting.
    pub meeting_id: Uuid,
    /// The transcript version the run processes.
    pub transcript_id: Uuid,
    /// The processing generation (a row of `meetings.process_run`).
    pub generation: i64,
    /// Why the run started (`transcript`, `regenerate`, `retry`).
    pub reason: String,
    /// The stage a retry starts at (`topics`, `links`, `tasks`, `publish`); absent for a run that
    /// starts from the model's answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}

/// The stages a retry can start at and the step each starts with. `insights` covers generate and
/// persist: persisting is the deterministic half of one stage.
pub(crate) const STAGES: [(&str, &str); 5] = [
    ("insights", "insights_generate"),
    ("topics", "topics_tag"),
    ("links", "links_sync"),
    ("tasks", "tasks_suggest"),
    ("publish", "search_publish"),
];

/// The attempts of a step job.
pub(crate) const MAX_ATTEMPTS: u32 = 5;

/// The steps of D9 in order.
const ORDER: [&str; 6] = [
    "insights_generate",
    "insights_persist",
    "topics_tag",
    "links_sync",
    "tasks_suggest",
    "search_publish",
];

/// Processes one transcript of one meeting.
pub struct MeetingsProcess(pub(crate) MeetingsDeps);

impl Workflow for MeetingsProcess {
    const KIND: &'static str = PROCESS_KIND;
    const VERSION: u32 = 1;
    const SCHEMA: wrapt_db::Schema = SCHEMA;
    const START: &'static str = ORDER[0];
    const STEPS: &'static [&'static str] = &ORDER;
    const TIMEOUT: Duration = Duration::from_secs(10 * 60);
    const MAX_ATTEMPTS: u32 = MAX_ATTEMPTS;

    type Data = ProcessData;

    fn queue(&self, step: &str) -> &'static str {
        match step {
            "insights_generate" | "topics_tag" => "llm",
            _ => "default",
        }
    }

    fn step<'a>(
        &'a self,
        step: &'a str,
        cx: &'a mut StepCx<Self::Data>,
    ) -> BoxFuture<'a, Result<Next, StepError>> {
        Box::pin(async move {
            let deps = &self.0;
            match step {
                "insights_generate" => process::generate::run(deps, cx).await,
                "insights_persist" => process::persist::run(deps, cx).await,
                "topics_tag" => process::topics::run(deps, cx).await,
                "links_sync" => process::links::run(deps, cx).await,
                "tasks_suggest" => process::suggest::run(deps, cx).await,
                "search_publish" => process::publish::run(deps, cx).await,
                other => Err(StepError::permanent(
                    "unknown_step",
                    format!("no step {other}"),
                )),
            }
        })
    }
}

/// The registration for `AppBuilder::workflow_with` and test job registries.
#[must_use]
pub fn process_workflow(deps: MeetingsDeps) -> WorkflowRegistration {
    WorkflowRegistration::new(std::sync::Arc::new(MeetingsProcess(deps)))
}
