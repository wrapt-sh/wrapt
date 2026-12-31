//! The sandbox host port (AG7 D8): how Loops starts and stops a `sandbox` run's session. Threads
//! implements it; until then the composition root binds an unavailable host.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use wrapt_core::id::UserId;
use wrapt_core::{Ctx, Timestamp};

use crate::{LoopAgent, RunMode, TriggerKind};

/// What the host needs to start one run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoopRunRequest {
    /// The run's reference, `L-3/run-42`; the host starts at most one session per reference.
    pub run_ref: String,
    /// The loop's key.
    pub loop_key: String,
    /// The run number.
    pub run_number: i64,
    /// The pinned version number.
    pub version: u32,
    /// `normal` or `test`.
    pub mode: RunMode,
    /// The user the run acts for.
    pub owner: UserId,
    /// The platform project the run (and its thread) belongs to: the loop's own project
    /// (ADR-0112). `None` until Loops carries a project; the machine spec's `project` then
    /// governs.
    #[serde(default)]
    pub project: Option<uuid::Uuid>,
    /// The coding agent.
    pub agent: LoopAgent,
    /// The model.
    pub model: Option<String>,
    /// The reasoning effort.
    pub effort: Option<String>,
    /// The instructions (untrusted for the platform, trusted for the agent).
    pub instructions: String,
    /// Template inputs.
    pub inputs: Value,
    /// The machine spec (repos, size).
    pub machine: Value,
    /// Skills to install.
    pub skills: Vec<String>,
    /// The grant's scopes (`tasks:read`, `tasks:write`, ...).
    pub scopes: Vec<String>,
    /// The grant's toolsets.
    pub toolsets: Vec<String>,
    /// The data classes the run may read: the version's declared classes the owner holds
    /// (never `secrets`), computed as for worker grants (LOOP-FR-05). The host grants exactly
    /// these and the thread inherits the class.
    #[serde(default)]
    pub data_classes: Vec<String>,
    /// The version's declared integration reads (`github`; LOOP-FR-05). For a loop run,
    /// the host delivers an integration's credential only when it is declared here.
    #[serde(default)]
    pub integrations: Vec<String>,
    /// The exact tools the run may call; the host requires the gateway to enforce it.
    pub allowed_tools: Vec<String>,
    /// The write policies in ADR-0012's form.
    pub policies: Value,
    /// What started the run.
    pub trigger_kind: TriggerKind,
    /// The trigger's idempotency key.
    pub trigger_key: String,
    /// When the last successful run of the loop finished.
    pub last_successful_run_at: Option<Timestamp>,
    /// When the run must be over.
    pub deadline_at: Timestamp,
}

/// A started session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostRun {
    /// The `loop_run` thread, `TH-n`.
    pub thread_ref: String,
}

/// Why the host failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostError {
    /// No capacity right now; transient.
    #[error("the host is busy")]
    Busy,
    /// The capacity bucket is exhausted; transient.
    #[error("capacity exhausted")]
    CapacityExhausted,
    /// The machine failed to boot; transient.
    #[error("the machine failed to boot")]
    Boot,
    /// The host did not answer in time; transient.
    #[error("the host timed out")]
    Timeout,
    /// There is no host in this deployment.
    #[error("no sandbox host is available")]
    Unavailable,
    /// The host refused the request; not transient.
    #[error("the host refused the request")]
    Rejected,
}

impl HostError {
    /// Whether a retry may help (LOOP-FR-24).
    #[must_use]
    pub const fn transient(&self) -> bool {
        matches!(
            self,
            Self::Busy | Self::CapacityExhausted | Self::Boot | Self::Timeout
        )
    }
}

/// Starts and stops sandbox sessions for runs.
#[wrapt_core::contract]
#[async_trait]
pub trait LoopRunHost: Send + Sync {
    /// Starts the session of `request`.
    ///
    /// **Idempotent by `request.run_ref`:** Loops calls `start` again when a step is retried
    /// after a lost commit or a transient error, so a second call for a reference that already
    /// has a session returns the same [`HostRun`] and starts nothing. The session ends its run by
    /// calling `loops.report_run` from the VM, or the host reports through
    /// `LoopsService::sandbox_finished`.
    ///
    /// # Errors
    /// [`HostError`].
    async fn start(&self, cx: &Ctx, request: LoopRunRequest) -> Result<HostRun, HostError>;

    /// Stops the session `thread_ref`. Stopping a session that is gone succeeds.
    ///
    /// # Errors
    /// [`HostError`]; a transient one is retried.
    async fn stop(&self, cx: &Ctx, thread_ref: &str) -> Result<(), HostError>;

    /// Stops the session of the run `run_ref` (`L-3/run-42`), if one exists: the cleanup for a run
    /// that ended before Loops recorded the thread of a `start` whose commit was lost (AG6d D15).
    /// A reference without a session succeeds.
    ///
    /// # Errors
    /// [`HostError`]; a transient one is retried.
    async fn stop_run(&self, _cx: &Ctx, _run_ref: &str) -> Result<(), HostError> {
        Ok(())
    }

    /// The machine usage of the session `thread_ref` so far, for example
    /// `{"sandbox_seconds": 421}`; `None` when unknown. Loops records it when the run ended
    /// without usage of its own (the VM agent reported first). Best effort: an error only logs.
    ///
    /// # Errors
    /// [`HostError`].
    async fn usage(&self, _cx: &Ctx, _thread_ref: &str) -> Result<Option<Value>, HostError> {
        Ok(None)
    }

    /// The machine usage of the session of the run `run_ref`, for the cleanup that has no thread
    /// reference (the lost-start path of [`stop_run`](Self::stop_run)); `None` when there is no
    /// session or the usage is unknown. Best effort: an error only logs.
    ///
    /// # Errors
    /// [`HostError`].
    async fn usage_for_run(&self, _cx: &Ctx, _run_ref: &str) -> Result<Option<Value>, HostError> {
        Ok(None)
    }

    /// Whether this deployment can start sandbox sessions.
    fn available(&self) -> bool;

    /// Why the host is unavailable, in words a person can read; `None` for the default reason.
    fn unavailable_reason(&self) -> Option<String> {
        None
    }
}
