//! The Lima runner seam and its DTOs (OV4i, ADR-0125 section 3): a Lima VM on the computer the
//! server runs on, set up from Admin. `wrapt-app` implements [`LimaRunnerHost`]; Threads holds
//! the guarded settings, the account, the profile and the audit trail.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_core::Timestamp;

/// Where the thread image would come from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LimaImageSource {
    /// A published image, pulled into the VM.
    Published,
    /// The source tree on this computer, built in the VM.
    Source,
    /// No image is on offer.
    #[default]
    None,
}

/// A reason Lima cannot be set up here, or that a request was refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LimaRefusal {
    /// A stable code (`unsupported_os`, `lima_missing`, `profile_name_taken`, ...).
    pub code: String,
    /// A sentence for people.
    pub message: String,
}

/// What the server knows about this machine for the Lima runner.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimaHostFacts {
    /// Why this machine cannot run it; empty when it can.
    pub reasons: Vec<LimaRefusal>,
    /// Where the thread image would come from.
    pub image_source: LimaImageSource,
}

/// Where the Lima runner is in its life.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LimaRunnerState {
    /// Not set up, or turned off.
    #[default]
    Off,
    /// The setup steps are running.
    SettingUp,
    /// The runner is on; its controller is being started.
    Starting,
    /// The controller runs and has announced its profile.
    Running,
    /// The last setup failed, or the controller could not be kept running.
    Failed,
    /// Being turned off.
    Stopping,
}

/// One step of the setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LimaStepId {
    /// Lima is installed and of a supported version.
    Lima,
    /// The VM exists and runs.
    Vm,
    /// The host guard is applied.
    Guard,
    /// The image mirror runs in the VM.
    Plane,
    /// The thread image is in the VM.
    Image,
    /// The runner profile, its account and its binding.
    Runner,
}

impl LimaStepId {
    /// Every step, in order.
    pub const ALL: [Self; 6] = [
        Self::Lima,
        Self::Vm,
        Self::Guard,
        Self::Plane,
        Self::Image,
        Self::Runner,
    ];
}

/// The state of one step.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LimaStepState {
    /// Not reached yet.
    #[default]
    Todo,
    /// Running now.
    Running,
    /// Done.
    Done,
    /// Nothing to do (already in place).
    Skipped,
    /// Failed.
    Failed,
}

/// One setup step with its state and times.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LimaStep {
    /// Which step.
    pub id: LimaStepId,
    /// Its state.
    pub state: LimaStepState,
    /// A short line about it; never a secret.
    pub detail: Option<String>,
    /// When it started.
    pub started_at: Option<Timestamp>,
    /// When it finished.
    pub finished_at: Option<Timestamp>,
}

impl LimaStep {
    /// A step that has not been reached.
    #[must_use]
    pub fn todo(id: LimaStepId) -> Self {
        Self {
            id,
            state: LimaStepState::Todo,
            detail: None,
            started_at: None,
            finished_at: None,
        }
    }
}

/// Why the last setup failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LimaError {
    /// The step that failed, when one did.
    pub step: Option<LimaStepId>,
    /// A stable code.
    pub code: String,
    /// One line for people; never a secret.
    pub message: String,
}

/// The sizes of the VM.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, schemars::JsonSchema,
)]
pub struct LimaSizes {
    /// CPUs.
    pub cpus: u32,
    /// Memory in GiB.
    pub memory_gib: u32,
    /// Disk in GiB.
    pub disk_gib: u32,
}

impl Default for LimaSizes {
    fn default() -> Self {
        Self {
            cpus: 4,
            memory_gib: 8,
            disk_gib: 60,
        }
    }
}

/// `GET /admin/lima-runner` and the answer of setup and disable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LimaRunnerStatus {
    /// Whether setup would be accepted right now.
    pub available: bool,
    /// Why not, with stable codes; empty when available.
    pub reasons: Vec<LimaRefusal>,
    /// Where it is in its life.
    pub state: LimaRunnerState,
    /// The setup steps, in order.
    pub steps: Vec<LimaStep>,
    /// Why the last setup failed, if it did.
    pub last_error: Option<LimaError>,
    /// The runner profile's name.
    pub profile: String,
    /// The VM's name.
    pub vm: String,
    /// The sizes of the last request, or the defaults.
    pub sizes: LimaSizes,
    /// Where the thread image would come from.
    pub image_source: LimaImageSource,
}

/// `POST /admin/lima-runner:setup`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LimaSetupBody {
    /// Acknowledges that threads of different people share the VM. Required.
    #[serde(default)]
    pub acknowledge: Option<bool>,
    /// CPUs (1 to 64); default 4.
    #[serde(default)]
    pub cpus: Option<u32>,
    /// Memory in GiB (2 to 256); default 8.
    #[serde(default)]
    pub memory_gib: Option<u32>,
    /// Disk in GiB (20 to 2048); default 60.
    #[serde(default)]
    pub disk_gib: Option<u32>,
}

/// The Lima runner as Threads sees it: what this machine can do, and the way to wake the
/// process that holds the runner. The server implements it (`wrapt-app`);
/// [`RefusingLimaRunner`] is the default.
#[wrapt_core::contract]
#[async_trait]
pub trait LimaRunnerHost: Send + Sync {
    /// What this machine looks like: the reasons it cannot run Lima and the image source.
    async fn facts(&self) -> LimaHostFacts;
    /// Wakes the lock holder after a setup request, so it starts the job at once.
    fn kick(&self);
    /// Wakes the lock holder after a disable request, so it stops the runner.
    async fn stop(&self);
}

/// The default [`LimaRunnerHost`]: one reason, "not available on this server".
#[derive(Debug, Clone, Copy, Default)]
pub struct RefusingLimaRunner;

#[async_trait]
impl LimaRunnerHost for RefusingLimaRunner {
    async fn facts(&self) -> LimaHostFacts {
        LimaHostFacts {
            reasons: vec![LimaRefusal {
                code: "not_available".to_owned(),
                message: "A Lima VM is not available on this server.".to_owned(),
            }],
            image_source: LimaImageSource::None,
        }
    }
    fn kick(&self) {}
    async fn stop(&self) {}
}
