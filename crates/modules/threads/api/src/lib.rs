//! The Threads contract (PRD-04, ADR-0050, ADR-0052, ADR-0054): ids, vocabulary, the service
//! trait, errors, the normalized chat event schema and the internal sandbox API.
//!
//! Other modules and the sandbox side (the control plane, `wrapt-threadd`, the console
//! gateway) depend on this crate without importing the Threads database or HTTP stack
//! (ADR-0002). It holds no `tokio`, `axum`, `sqlx` or `reqwest`.
//!
//! * [`events::v1`] is the normalized event schema of ADR-0052 section 7: what the driver emits,
//!   what `threads.event` stores and what `channel:thread:TH-n/output` carries.
//! * [`internal`] is the **stable internal sandbox API contract** (plan AG6a D4): paths, request
//!   and response bodies, fencing and idempotency rules of the routes under `/api/internal/sandbox`.
//!   The control plane (AG6c), threadd (AG6c) and the console gateway (AG4) build against it, so
//!   changes are additive only.
#![warn(missing_docs)]

mod dto;
mod enums;
mod error;
pub mod events;
mod home;
pub mod internal;
mod join;
mod lima;
mod pairing;
mod payloads;
mod pool;
mod project;
mod runner;
mod safety;
mod servers;
mod service;
mod skill;

pub use dto::*;
pub use enums::*;
pub use error::{REASON_EXTENSION, ThreadsError};
pub use home::{
    HomeAgentAnswer, HomeAgentRequest, HomeInstallInput, HomeInstallOutcome, HomeInstallStatus,
    HomeMachine, HomeRemoveOutcome, HomeReservation, LeftHome,
};
pub use join::{RunnerJoin, RunnerJoinState, SetJoinAddress, ThreadsRunnerJoins};
pub use lima::{
    LimaError, LimaHostFacts, LimaImageSource, LimaRefusal, LimaRunnerHost, LimaRunnerState,
    LimaRunnerStatus, LimaSetupBody, LimaSizes, LimaStep, LimaStepId, LimaStepState,
    RefusingLimaRunner,
};
pub use pairing::{
    ConfirmPairingInput, DiscoveredMachine, HelmTokenInput, PairMachineInput, PairingTokenInput,
    RunnerDiscovery, RunnerHelmToken, RunnerLinkDirection, RunnerLinkState, RunnerLinkStatus,
    RunnerLinkUpdate, RunnerPairing, RunnerPairingInstaller, RunnerPairingList,
    RunnerPairingMethod, RunnerPairingState, RunnerPairingSummary, RunnerPairingToken,
    ThreadsRunnerPairing,
};
pub use payloads::*;
pub use pool::*;
pub use project::*;
pub use runner::{
    AllowedFor, AllowedMode, EnableLocalRunner, EnableRunner, LocalRunnerAdminView,
    LocalRunnerError, LocalRunnerFacts, LocalRunnerHost, LocalRunnerRefusal, LocalRunnerState,
    LocalRunnerStatus, Prohibition, ProjectRunnerDefault, RefusingLocalRunner, RunnerCapabilities,
    RunnerChoices, RunnerDefault, RunnerInput, RunnerList, RunnerOption, RunnerPatch,
    RunnerProfile, RunnerRef, RunnerSecretNames, SetDefaultRunner, SetProjectDefaultRunner,
    SetRunnerSecret, ThreadRunner, ThreadsRunnerAdmin, ToolchainFacts, host_prohibitions,
};
pub use safety::*;
pub use servers::{
    AddMachineChoice, AddMachineOption, AwsLink, CloudConnectionOption, CostState,
    CreateRunnerServer, DestroyMode, DestroyRunnerServer, DigitalOceanChoices, DigitalOceanOptions,
    DigitalOceanRegion, DigitalOceanSize, HiddenWork, ProfileWork, RemainingKind, RemainingWork,
    RunnerServer, RunnerServerConnection, RunnerServerList, RunnerServerOptions,
    RunnerServerPairing, RunnerServerRef, ServerDestroyCheck, ServerProvider, ServerState,
    ServerUsage, ThreadsRunnerServers,
};
pub use service::ThreadsService;
pub use skill::*;

use wrapt_core::refs::Prefix;

wrapt_core::id!(
    /// Id of a thread (`threads.thread`), allocated before its first write.
    pub ThreadId
);
wrapt_core::id!(
    /// Id of a platform project (the registry's `projects.project`).
    pub ProjectId
);
wrapt_core::id!(
    /// Id of a library skill (`threads.skill`).
    pub SkillId
);
wrapt_core::id!(
    /// Id of a capacity bucket (`threads.capacity_bucket`).
    pub BucketId
);
wrapt_core::id!(
    /// Id of a seat credential (`threads.pool_credential`).
    pub CredentialId
);
wrapt_core::id!(
    /// Id of a seat lease (`threads.pool_lease`).
    pub LeaseId
);
wrapt_core::id!(
    /// Id of an approval request (`threads.approval`).
    pub ApprovalId
);
wrapt_core::id!(
    /// Id of a context reference (`threads.context_ref`).
    pub ContextRefId
);
wrapt_core::id!(
    /// Id of a stored large event field (`threads.event_blob`), served as `blob:<id>`.
    pub BlobId
);
wrapt_core::id!(
    /// Id of a pull request link (`threads.pr_link`).
    pub PrLinkId
);
wrapt_core::id!(
    /// Id of a handover (`threads.thread_handover`).
    pub HandoverId
);
wrapt_core::id!(
    /// Id of a recorded acceptance of pooled seats (`threads.pooled_acceptance`).
    pub AcceptanceId
);

/// The thread key prefix, `TH-1`.
pub const PREFIX: Prefix = Prefix::new("TH");
/// The module id and first segment of Threads event types and scopes.
pub const MODULE: &str = "threads";
/// The REST collection and realtime collection topic name.
pub const COLLECTION: &str = "threads";
/// The realtime channel kind, `channel:thread:TH-1/output`.
pub const CHANNEL_KIND: &str = "thread";
/// The persisted stream of normalized events; its offset is `threads.event.seq`.
pub const STREAM_OUTPUT: &str = "output";
/// The ephemeral stream of message and tool output deltas.
pub const STREAM_DELTA: &str = "delta";

/// The sandbox id of a thread number, `th-12`. It satisfies identity's charset
/// (`[A-Za-z0-9._:-]`) and the sandbox provider's (`[a-z0-9][a-z0-9-]{0,62}`).
#[must_use]
pub fn sandbox_id(number: u64) -> String {
    format!("th-{number}")
}
