//! What a run executes: the [`RunBody`] trait, the registry that maps a loop version to its
//! body, and the workflow state (AG7 D1). A body supplies the steps between the engine's
//! `prepare` and `finish`; the engine owns admission, the run record, retries, the grant and
//! every way a run ends.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_jobs::{Jobs, JobsError, WorkflowRegistration};

use super::cx::RunCx;
use super::error::RunError;
use super::workflow::LoopWorkflow;
use crate::LoopsDeps;

/// The shared first step of every run body workflow.
pub const PREPARE: &str = "prepare";
/// The shared last step.
pub const FINISH: &str = "finish";
/// The compensation step of a cancelled run.
pub const ABORT: &str = "abort";

/// Writes out a body's `STEPS`: `loop_steps!["collect", "write"]` is
/// `["prepare", "collect", "write", "finish", "abort"]`. The first body step is the one after
/// `prepare`.
#[macro_export]
macro_rules! loop_steps {
    ($($step:literal),* $(,)?) => {
        &["prepare", $($step,)* "finish", "abort"]
    };
}

/// The durable state of a run's workflow: small and content-free.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunData {
    /// The `loops.run` row.
    pub run_id: Uuid,
    /// Transient failures slept through so far (at most three).
    #[serde(default)]
    pub retries: u32,
    /// A body's own small durable state, handed from one of its steps to the next (the digest's
    /// keys, for instance). Keys and counts only, never content: at most 64 KiB.
    #[serde(default)]
    pub scratch: serde_json::Value,
}

/// Where the engine goes after a body step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BodyNext {
    /// Run this body step next (`finish` ends the run successfully).
    Goto(&'static str),
    /// Run `then` no earlier than `until`.
    Sleep {
        /// The time the next step may run.
        until: Timestamp,
        /// The next step.
        then: &'static str,
    },
    /// Wait for a durable signal (the sandbox host's report, for instance).
    Await {
        /// The signal to wait for.
        signal: &'static str,
        /// How long to wait.
        timeout: Duration,
        /// The step that receives the signal.
        then: &'static str,
        /// The step that runs when no signal arrives in time.
        on_timeout: &'static str,
    },
    /// The body is done: the run goes to `finish`.
    Done,
}

/// The coded part of a run: a template's steps, the agent loop or the sandbox hand-off.
///
/// Implementations declare their [`STEPS`](Self::STEPS) with [`loop_steps!`]; the engine
/// registers the body as the workflow `KIND` and calls [`step`](Self::step) for each name in
/// between `prepare` and `finish`.
#[async_trait]
pub trait RunBody: Send + Sync + 'static {
    /// The body's id: a workflow template's id, or `agent` or `sandbox`.
    const ID: &'static str;
    /// The workflow kind, `loops.execute.<id>`.
    const KIND: &'static str;
    /// Every step name, from [`loop_steps!`].
    const STEPS: &'static [&'static str];
    /// The timeout of one step attempt.
    const TIMEOUT: Duration = Duration::from_secs(15 * 60);
    /// The attempt limit of a step job (infrastructure failures, not run errors).
    const MAX_ATTEMPTS: u32 = 5;

    /// The queue the body's steps run on.
    fn queue(&self) -> &'static str {
        "default"
    }

    /// Runs one body step. Writes go through [`RunCx::tx`], which commits with the step.
    ///
    /// # Errors
    /// A [`RunError`]: a transient one is retried by the engine, any other ends the run.
    async fn step(&self, name: &str, cx: &mut RunCx<'_>) -> Result<BodyNext, RunError>;

    /// Whether `step` still runs after the run passed its wall clock. The engine otherwise ends a
    /// run at the deadline before calling the body; a cleanup step (the sandbox's `stop_host`)
    /// opts in to run first.
    fn runs_after_deadline(&self, _step: &str) -> bool {
        false
    }

    /// Whether the run has anything to do; `false` ends it as `skipped`. Called by `prepare`
    /// after the grant is issued.
    ///
    /// # Errors
    /// A [`RunError`] (class `precondition_error` when the check itself fails).
    async fn precondition(&self, _cx: &RunCx<'_>) -> Result<bool, RunError> {
        Ok(true)
    }

    /// Cleanup when the run is cancelled or times out, before the engine ends it. Failures are
    /// the body's to log; the run ends either way.
    async fn on_abort(&self, _cx: &mut RunCx<'_>) {}
}

/// A registered body, type-erased for admission.
pub(crate) trait BodyDriver: Send + Sync {
    fn registration(&self) -> WorkflowRegistration;
    fn start<'a>(
        &'a self,
        jobs: &'a Jobs,
        tx: &'a mut Tx,
        run_ref: &'a str,
        data: &'a RunData,
    ) -> BoxFuture<'a, Result<wrapt_jobs::RunId, JobsError>>;
}

struct Driver<B: RunBody>(Arc<LoopWorkflow<B>>);

impl<B: RunBody> BodyDriver for Driver<B> {
    fn registration(&self) -> WorkflowRegistration {
        WorkflowRegistration::new(self.0.clone())
    }

    fn start<'a>(
        &'a self,
        jobs: &'a Jobs,
        tx: &'a mut Tx,
        run_ref: &'a str,
        data: &'a RunData,
    ) -> BoxFuture<'a, Result<wrapt_jobs::RunId, JobsError>> {
        Box::pin(async move {
            jobs.workflows()
                .start::<LoopWorkflow<B>>(tx, run_ref, data)
                .await
        })
    }
}

/// The bodies of this process, by id. One handle is shared by the service (admission starts the
/// right workflow) and the workflows (`finish` starts the next queued run). Adding a body is one
/// call: `bodies.add(&deps, MyBody::new(..))` returns the workflow registration for
/// `AppBuilder::workflow_with`.
#[derive(Clone, Default)]
pub struct Bodies {
    inner: Arc<RwLock<BTreeMap<&'static str, Arc<dyn BodyDriver>>>>,
}

impl std::fmt::Debug for Bodies {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.ids()).finish()
    }
}

impl Bodies {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `body` and returns the workflow registration the composition root hands to
    /// `AppBuilder::workflow_with`.
    ///
    /// # Panics
    /// When a body with the same id is registered twice (a wiring bug).
    pub fn add<B: RunBody>(&self, deps: &LoopsDeps, body: B) -> WorkflowRegistration {
        let driver = Arc::new(Driver(Arc::new(LoopWorkflow::new(body, deps.clone()))));
        let registration = driver.registration();
        let mut map = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            map.insert(B::ID, driver).is_none(),
            "run body `{}` is registered twice",
            B::ID
        );
        registration
    }

    /// The ids of the registered bodies.
    #[must_use]
    pub fn ids(&self) -> BTreeSet<String> {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .map(|id| (*id).to_owned())
            .collect()
    }

    pub(crate) fn get(&self, id: &str) -> Option<Arc<dyn BodyDriver>> {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .cloned()
    }
}

/// The body id a version runs: the template's id for `workflow`, else the class name.
pub(crate) fn body_id(class: &str, template: Option<&str>) -> String {
    match (class, template) {
        ("workflow", Some(t)) => t.split('@').next().unwrap_or(t).to_owned(),
        (other, _) => other.to_owned(),
    }
}
