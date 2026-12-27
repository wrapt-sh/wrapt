//! State and step reports: the control plane tells the core what the sandbox actually is.

use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use wrapt_core::Timestamp;

use crate::{FailureClass, SandboxDesiredState, SandboxState, StepState};

/// The provider operation a state report belongs to. The name goes into the
/// [`crate::internal::ClientToken`], so a retried operation is the same operation at the provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transition {
    /// Claim a machine.
    Claim,
    /// Create the workspace volume (from a snapshot when resuming cold).
    CreateWorkspace,
    /// Attach the workspace and boot.
    Attach,
    /// Detach the workspace (removes runtime files such as seats).
    Detach,
    /// Snapshot the workspace.
    Snapshot,
    /// Terminate the machine.
    Terminate,
    /// Delete the workspace volume.
    DeleteWorkspace,
    /// Delete the snapshot.
    DeleteSnapshot,
    /// No operation: the reconciler observed this state.
    Observe,
}

impl Transition {
    /// The snake_case wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claim => "claim",
            Self::CreateWorkspace => "create_workspace",
            Self::Attach => "attach",
            Self::Detach => "detach",
            Self::Snapshot => "snapshot",
            Self::Terminate => "terminate",
            Self::DeleteWorkspace => "delete_workspace",
            Self::DeleteSnapshot => "delete_snapshot",
            Self::Observe => "observe",
        }
    }
}

/// CPU and memory limits of a machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineLimits {
    /// Number of CPUs.
    pub cpus: u32,
    /// Memory in MiB.
    pub memory_mib: u64,
}

/// The machine behind a sandbox, as the provider reports it. Stored as `threads.sandbox.machine`;
/// `address` is the machine's address from `booting` on (the Threads egress directory lists it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineInfo {
    /// The provider's machine id.
    pub id: String,
    /// The machine's address. Changes on every resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<IpAddr>,
    /// The image reference the machine booted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// CPU and memory limits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<MachineLimits>,
    /// The zone it runs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
    /// When it started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Timestamp>,
    /// The skills and tools the image gives the agent (the thread screen's Wrapt section).
    /// Optional and additive: older control planes do not send it. Stored with the machine
    /// info and served as `Thread.harness` (the wire name is kept this release, ADR-0113).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "harness",
        alias = "workplace"
    )]
    pub wrapt: Option<crate::WraptInfo>,
    /// What the guest announced it can do (ADR-0094): `skills_v1` means threadd receives
    /// library skills with `need_skill`. Optional and additive: older control planes and
    /// guests send none, and the core refuses to start a thread with library skills on them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
}

/// The capability a guest announces when it can receive library skills (ADR-0094).
pub const CAPABILITY_SKILLS_V1: &str = "skills_v1";

/// The capability a guest announces when it can materialise plugin harness content (PL6): the
/// binding's `harnesses` and `need_skill` with a `plugin`.
pub const CAPABILITY_HARNESS_V1: &str = "harness_v1";

/// The capability threadd announces in its `hello` when it handles the `refresh_credentials`
/// driver command (request a credentials delivery at once).
pub const CAPABILITY_REFRESH_CREDENTIALS_V1: &str = "refresh_credentials_v1";

/// The capability a guest announces when it starts a new branch from `RepoSpec.start_from`
/// where a repository has that branch (threads-composer E6, TC3). A thread with a start branch
/// on a machine without it fails at start; a create on a runner whose guests last announced no
/// such capability is refused up front.
pub const CAPABILITY_START_FROM_V1: &str = "start_from_v1";

/// The capability a guest announces when it downloads a `send` command's attachments into the
/// workspace before the agent sees the message (threads-composer E6, TC6). A thread whose first
/// input names attachments on a machine without it fails at start; a post or create that needs
/// it is refused up front.
pub const CAPABILITY_ATTACHMENTS_V1: &str = "attachments_v1";

/// The capability the control plane appends to the list it reports when it can relay the
/// `refresh_credentials` driver command to the guest. The core sends the command only when the
/// machine record holds both this and [`CAPABILITY_REFRESH_CREDENTIALS_V1`].
pub const CAPABILITY_RELAY_REFRESH_CREDENTIALS_V1: &str = "relay_refresh_credentials_v1";

/// The capability threadd announces in its `hello` when it handles model controls (ADR-0052
/// amendment 2026-12-04): the binding's `effort` and `fast`, the `auto` permission mode and the
/// `set_model` driver command.
pub const CAPABILITY_MODEL_CONTROLS_V1: &str = "model_controls_v1";

/// The capability the control plane appends to the list it reports when it can relay the
/// `set_model` driver command and `set_permission_mode` with `auto`. The core sends either only
/// when the machine record holds both this and [`CAPABILITY_MODEL_CONTROLS_V1`].
pub const CAPABILITY_RELAY_MODEL_CONTROLS_V1: &str = "relay_model_controls_v1";

/// The capability threadd announces in its `hello` when its driver treats a `set_model` without
/// `effort` as the model's own default effort (OS5b-1, ADR-0052 amendment 2026-12-10): Claude
/// Code clears the effort it was given. The core sends `effort: null` to a Claude thread only
/// when the machine record holds it (an older driver keeps the earlier effort); the control plane
/// relays `set_model` unchanged, so it needs no relay capability.
pub const CAPABILITY_EFFORT_DEFAULT_V1: &str = "effort_default_v1";

/// The capability threadd announces in its `hello` when it runs a `send` with `plan` in the
/// agent's plan mode and turns the agent's plan into a `plan` approval (threads-composer TC5,
/// ADR-0052 amendment 2026-12-05).
pub const CAPABILITY_PLAN_MODE_V1: &str = "plan_mode_v1";

/// The capability the control plane appends to the list it reports when it relays a `send`
/// with its `plan` flag. The core sends `plan` only when the machine record holds both this and
/// [`CAPABILITY_PLAN_MODE_V1`]: an older control plane would drop the flag and the agent would
/// act instead of planning.
pub const CAPABILITY_RELAY_PLAN_MODE_V1: &str = "relay_plan_mode_v1";

/// The capability threadd announces in its `hello` when it reports `git.status` (TC8). Without
/// it the core does not serve `Thread.git`: a report from a machine that cannot keep it current
/// is never shown.
pub const CAPABILITY_GIT_STATUS_V1: &str = "git_status_v1";

/// The capability threadd announces in its `hello` when its driver reports `context.report`
/// (TC10). Without it the core does not serve `Thread.context_usage`: a figure the machine cannot
/// keep current is never shown.
pub const CAPABILITY_CONTEXT_V1: &str = "context_v1";

/// The capability threadd announces in its `hello` when it runs OpenCode threads (ADR-0118
/// OS5c-1): the `opencode` agent, the `anthropic_api_key` and `openai_api_key` seat types, and the
/// OpenCode driver adapter. An OpenCode thread needs it and [`CAPABILITY_RELAY_OPENCODE_V1`].
pub const CAPABILITY_OPENCODE_V1: &str = "opencode_v1";

/// The capability the control plane appends to the list it reports when it can carry OpenCode
/// threads: it decodes the API-key seat types of a `SeatDelivery`. An older control plane cannot,
/// so the core starts an OpenCode thread only where the machine record holds both this and
/// [`CAPABILITY_OPENCODE_V1`].
pub const CAPABILITY_RELAY_OPENCODE_V1: &str = "relay_opencode_v1";

/// The capability threadd announces in its `hello` when it opens OpenCode's terminal as the
/// console of an OpenCode thread (ADR-0118, OS5c-2). Without it the thread is chat only: the core
/// refuses the switch and serves `runner.agent_console: false`.
pub const CAPABILITY_OPENCODE_CONSOLE_V1: &str = "opencode_console_v1";

/// The class of a reported error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportErrorClass {
    /// The VM could not be created or booted. Fatal.
    Boot,
    /// A repository could not be cloned. Fatal.
    RepoAccess,
    /// The driver could not start. Fatal.
    DriverFailed,
    /// A step timed out. Fatal.
    Timeout,
    /// The provider has no capacity: the thread goes back to `queued`.
    Capacity,
    /// A transient provider problem: the control plane retries, the thread does not change.
    Provider,
}

impl ReportErrorClass {
    /// The thread failure class for the fatal classes, `None` for `capacity` and `provider`.
    #[must_use]
    pub const fn failure_class(self) -> Option<FailureClass> {
        match self {
            Self::Boot => Some(FailureClass::Boot),
            Self::RepoAccess => Some(FailureClass::RepoAccess),
            Self::DriverFailed => Some(FailureClass::DriverFailed),
            Self::Timeout => Some(FailureClass::Timeout),
            Self::Capacity | Self::Provider => None,
        }
    }
}

/// An error attached to a state report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportError {
    /// What kind of error.
    pub class: ReportErrorClass,
    /// Whether the control plane will retry on its own.
    pub retryable: bool,
    /// A short explanation without content (shown on the failed card).
    pub detail: String,
}

/// `POST /sandbox/{id}/state`: the control plane's report of a transition.
///
/// **Idempotent** per `(sandbox, generation, transition, attempt)`: a repeat is answered with
/// `duplicate = true` and changes nothing. **Fenced** by `generation`: a report for an old
/// generation is refused with `409 stale_generation`. The thread status follows the reported
/// state (plan D2): `suspended_*` makes the thread `suspended`; a fatal `error.class` makes it
/// `failed`; `capacity` puts it back to `queued`.
///
/// Refs are cleared by the transition that deletes them, with no field of their own: a report
/// with `transition = delete_workspace` and no `error` clears the sandbox's `workspace_ref`, and
/// `transition = delete_snapshot` with no `error` clears its `snapshot_ref`. A report with an
/// `error` clears nothing (the delete is retried). `workspace_ref` and `snapshot_ref` in a
/// report otherwise only set a ref, never clear it. This is what lets a `cold`, `finished` or
/// `purged` sandbox converge and leave `GET /sandbox/commands`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateReport {
    /// The generation the control plane acted for.
    pub generation: u64,
    /// The operation this report belongs to.
    pub transition: Transition,
    /// Attempt number of the operation, starting at 1.
    pub attempt: u64,
    /// The sandbox state now.
    pub state: SandboxState,
    /// The machine, once there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineInfo>,
    /// The workspace volume reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_ref: Option<String>,
    /// The snapshot reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_ref: Option<String>,
    /// Whether the workspace has uncommitted changes (so finishing asks for `force`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dirty: Option<bool>,
    /// Why the transition failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ReportError>,
    /// A runner capability the requested transition needs and the runner lacks (ADR-0117
    /// section 1). Additive: an older control plane never sends it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsupported: Option<UnsupportedFeature>,
    /// The lease epoch of the profile the sender owns (OS4b, ADR-0117 section 5). Absent from
    /// an older control plane; refused with `409 stale_epoch` when lower than the profile's
    /// lease epoch, or when absent for a profile a fenced owner has held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
    /// The OS user a `host` runner started the thread as (OS4d, prohibition 7). Sent with the
    /// first `ready` report; the core audits it, and refuses a `ready` of a host sandbox
    /// without it. Additive: other runners never send it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_user: Option<String>,
}

/// A runner feature the control plane could not offer for the desired state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnsupportedFeature {
    /// The runner has no snapshots, so the desired state `cold` is not offered.
    Snapshots,
}

/// The answer to a [`StateReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateAck {
    /// The sandbox's current generation.
    pub generation: u64,
    /// The desired state now, so the control plane can continue without another poll.
    pub desired: SandboxDesiredState,
    /// True when this `(generation, transition, attempt)` was already recorded.
    pub duplicate: bool,
}

/// The step keys of THR-FR-10, in order. `reserve_capacity` is the core's own and is never
/// reported by the control plane.
pub mod step_keys {
    /// Reserving capacity (core).
    pub const RESERVE_CAPACITY: &str = "reserve_capacity";
    /// Starting the VM.
    pub const START_VM: &str = "start_vm";
    /// Attaching the workspace.
    pub const ATTACH_WORKSPACE: &str = "attach_workspace";
    /// Fetching repositories.
    pub const FETCH_REPOS: &str = "fetch_repos";
    /// Running repo setup (background; a failure is a warning, not a failure of the thread).
    pub const RUN_REPO_SETUP: &str = "run_repo_setup";
    /// Starting the agent.
    pub const START_AGENT: &str = "start_agent";
    /// Connecting company data.
    pub const CONNECT_COMPANY_DATA: &str = "connect_company_data";
    /// Every key in display order.
    pub const ALL: &[&str] = &[
        RESERVE_CAPACITY,
        START_VM,
        ATTACH_WORKSPACE,
        FETCH_REPOS,
        RUN_REPO_SETUP,
        START_AGENT,
        CONNECT_COMPANY_DATA,
    ];
}

/// One provisioning step in a [`StepReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepItem {
    /// One of [`step_keys::ALL`], or `<plugin>.<id>` of a step of a harness pinned to the thread
    /// (PL6).
    pub key: String,
    /// Where the step stands.
    pub state: StepState,
    /// When it started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Timestamp>,
    /// When it ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Timestamp>,
    /// A short note, such as the reason a step failed. No content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// `POST /sandbox/{id}/steps`: step progress for one generation. Replaces the listed steps'
/// rows (last write wins per key); idempotent. A `run_repo_setup` step ending `failed` appends a
/// `setup.failed` warning to the chat and does not fail the thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepReport {
    /// The generation the steps belong to; stale -> `409 stale_generation`.
    pub generation: u64,
    /// The steps whose state changed.
    pub steps: Vec<StepItem>,
    /// The sender's lease epoch (see [`StateReport::epoch`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
}

/// The answer to a [`StepReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepAck {
    /// How many steps were recorded.
    pub recorded: u64,
}
