//! Durable workflow definitions, registration and transactional start (ADR-0007, SV9).

use std::any::TypeId;
use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use wrapt_core::id;
use wrapt_core::time::Timestamp;
use wrapt_db::Schema;

use crate::{JobError, JobHandler, Jobs};

mod admin;
mod cancel;
mod cx;
pub(crate) mod engine;
pub(crate) mod start;
pub(crate) mod transition;

pub use admin::{RunFilter, RunRow, RunView, SignalRow, StepRow, WorkflowVersion};
pub use cancel::WorkflowCancel;
pub use cx::StepCx;
pub use start::Workflows;

id!(
    /// Id of a durable workflow run (`jobs.workflow_run`).
    pub RunId
);
id!(
    /// Id of a workflow signal (`jobs.workflow_signal`).
    pub SignalId
);

/// What a workflow step returns when it cannot proceed; the job worker supplies retries,
/// snoozes and cancellation without a separate workflow error model.
pub type StepError = JobError;

/// A durable state machine whose steps run as jobs of [`KIND`](Self::KIND).
///
/// Database writes use [`StepCx::tx`]; external side effects use
/// [`StepCx::idempotency_key`] and observe [`StepCx::cancelled`].
pub trait Workflow: Send + Sync + 'static {
    /// The registered kind (`module.name`), also used by its step jobs.
    const KIND: &'static str;
    /// The version stored on newly started runs.
    const VERSION: u32;
    /// The oldest stored version this definition still understands.
    const MIN_VERSION: u32 = Self::VERSION;
    /// The module schema whose role the step's lazy transaction assumes.
    const SCHEMA: Schema;
    /// The first step of a new run; it must occur in [`STEPS`](Self::STEPS).
    const START: &'static str;
    /// Every stable step name this version understands.
    const STEPS: &'static [&'static str];
    /// An optional step that compensates a cancelled run.
    const COMPENSATE: Option<&'static str> = None;
    /// The timeout of one step attempt, between one second and 24 hours.
    const TIMEOUT: Duration;
    /// The default attempt limit of a step job.
    const MAX_ATTEMPTS: u32 = 20;
    /// Whether discarding a step job raises an alert.
    const CRITICAL: bool = false;

    /// Small durable state; serialised data is limited to 64 KiB.
    type Data: Serialize + DeserializeOwned + Send + Sync + 'static;

    /// The registered queue on which `step` runs.
    fn queue(&self, step: &str) -> &'static str;

    /// The attempt limit of `step`, validated for every declared step at registration.
    fn max_attempts(&self, _step: &str) -> u32 {
        Self::MAX_ATTEMPTS
    }

    /// Runs one attempt of `step`, updating the state through `cx`.
    fn step<'a>(
        &'a self,
        step: &'a str,
        cx: &'a mut StepCx<Self::Data>,
    ) -> BoxFuture<'a, Result<Next, StepError>>;
}

/// The transition a successful step commits with its data and module writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    /// Continue at this step immediately.
    Goto(&'static str),
    /// Resume at `then` no earlier than `until`.
    Sleep {
        /// The time the next step may run.
        until: Timestamp,
        /// The next step.
        then: &'static str,
    },
    /// Wait for a durable signal, taking the timeout branch if none arrives in time.
    Await {
        /// The signal name to consume, including one that arrived early.
        signal: &'static str,
        /// How long the run waits.
        timeout: Duration,
        /// The step to run with the consumed signal.
        then: &'static str,
        /// The step to run without a signal when the wait expires.
        on_timeout: &'static str,
    },
    /// Finish successfully.
    Complete,
    /// Finish with this content-free error message.
    Fail(String),
}

/// The durable state of a workflow run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunState {
    /// A step job is queued or running.
    Running,
    /// Sleeping or awaiting a signal.
    Waiting,
    /// Finished successfully.
    Completed,
    /// Finished unsuccessfully.
    Failed,
    /// Cancelled, possibly with compensation still to finish.
    Cancelled,
}

impl RunState {
    /// The value stored in `jobs.workflow_run.state`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Parses a stored run state.
    #[must_use]
    pub fn parse(state: &str) -> Option<Self> {
        Some(match state {
            "running" => Self::Running,
            "waiting" => Self::Waiting,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => return None,
        })
    }

    /// Whether normal steps have ended; a cancelled run can still be compensating.
    #[must_use]
    pub const fn is_final(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

/// Per-run options for [`Workflows::start_with`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StartOptions {
    /// The absolute wall-clock deadline, enforced by a separate deadline job.
    pub deadline: Option<Timestamp>,
}

/// A durable signal consumed by the step reached through an `Await`.
#[derive(Debug, Clone, PartialEq)]
pub struct Signal {
    /// The signal name.
    pub name: String,
    /// Its small JSON payload.
    pub payload: Value,
    /// When the signaller inserted it, from the injected clock.
    pub received_at: Timestamp,
}

impl Signal {
    /// Decodes the signal payload without exposing content in errors.
    ///
    /// # Errors
    /// A permanent `invalid_signal` error when the payload does not decode.
    pub fn payload_as<T: DeserializeOwned>(&self) -> Result<T, StepError> {
        serde_json::from_value(self.payload.clone()).map_err(|error| {
            StepError::permanent(
                "invalid_signal",
                format!("signal payload does not decode ({:?})", error.classify()),
            )
        })
    }
}

/// The object-safe per-step resolvers retained with an erased registration.
pub(crate) trait WorkflowRoutes: Send + Sync {
    fn queue(&self, step: &str) -> &'static str;
    fn max_attempts(&self, step: &str) -> u32;
}

impl<W: Workflow> WorkflowRoutes for W {
    fn queue(&self, step: &str) -> &'static str {
        Workflow::queue(self, step)
    }

    fn max_attempts(&self, step: &str) -> u32 {
        Workflow::max_attempts(self, step)
    }
}

/// Definition metadata available to the engine, cancellation and startup inspection.
pub(crate) struct WorkflowEntry {
    pub(crate) kind: &'static str,
    pub(crate) type_id: TypeId,
    pub(crate) version: u32,
    pub(crate) min_version: u32,
    pub(crate) start: &'static str,
    pub(crate) steps: &'static [&'static str],
    pub(crate) compensate: Option<&'static str>,
    pub(crate) schema: Schema,
    pub(crate) max_attempts: u32,
    pub(crate) timeout: Duration,
    pub(crate) critical: bool,
    pub(crate) routes: Arc<dyn WorkflowRoutes>,
}

/// A type-erased workflow registration for composition factories.
#[derive(Clone)]
pub struct WorkflowRegistration {
    pub(crate) entry: Arc<WorkflowEntry>,
    pub(crate) handler: Arc<dyn JobHandler>,
}

impl WorkflowRegistration {
    /// The workflow kind, also reserved as its step jobs' kind during composition.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        self.entry.kind
    }

    /// Erases a workflow value while retaining its definition and its step job handler.
    #[must_use]
    pub fn new<W: Workflow>(workflow: Arc<W>) -> Self {
        Self {
            entry: Arc::new(WorkflowEntry {
                kind: W::KIND,
                type_id: TypeId::of::<W>(),
                version: W::VERSION,
                min_version: W::MIN_VERSION,
                start: W::START,
                steps: W::STEPS,
                compensate: W::COMPENSATE,
                schema: W::SCHEMA,
                max_attempts: W::MAX_ATTEMPTS,
                timeout: W::TIMEOUT,
                critical: W::CRITICAL,
                routes: workflow.clone(),
            }),
            handler: Arc::new(engine::StepHandler::new(workflow)),
        }
    }
}

impl std::fmt::Debug for WorkflowRegistration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkflowRegistration")
            .field("kind", &self.entry.kind)
            .field("version", &self.entry.version)
            .finish_non_exhaustive()
    }
}

impl Jobs {
    /// The transactional workflow operations of this handle.
    #[must_use]
    pub fn workflows(&self) -> Workflows<'_> {
        Workflows { jobs: self }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_states_and_ids_round_trip() {
        for state in [
            RunState::Running,
            RunState::Waiting,
            RunState::Completed,
            RunState::Failed,
            RunState::Cancelled,
        ] {
            assert_eq!(RunState::parse(state.as_str()), Some(state));
            assert_eq!(
                state.is_final(),
                !matches!(state, RunState::Running | RunState::Waiting)
            );
        }
        assert_eq!(RunState::parse("unknown"), None);
        let run = RunId::new();
        assert_eq!(
            serde_json::from_value::<RunId>(serde_json::to_value(run).unwrap()).unwrap(),
            run
        );
        let signal = SignalId::new();
        assert_eq!(
            serde_json::from_value::<SignalId>(serde_json::to_value(signal).unwrap()).unwrap(),
            signal
        );
        assert_eq!(StartOptions::default().deadline, None);
    }

    #[test]
    fn signal_decode_errors_do_not_expose_payload_content() {
        let signal = Signal {
            name: "review.decided".into(),
            payload: serde_json::json!("private fixture payload"),
            received_at: "2026-10-25T00:00:00Z".parse().unwrap(),
        };
        let error = signal.payload_as::<u64>().unwrap_err();
        assert!(matches!(
            error,
            StepError::Permanent {
                code: "invalid_signal",
                ..
            }
        ));
        assert!(!error.to_string().contains("private fixture payload"));
    }
}
