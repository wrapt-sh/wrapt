//! Stable service errors and their ADR-0004 codes.
//!
//! The plan names several Threads-specific outcomes (`uncommitted_changes`, `no_eligible_seat`,
//! ...). They map onto existing [`ErrorCode`]s, and [`ThreadsError::reason`] returns the stable
//! machine string the HTTP layer adds as the `reason` problem extension (`code` is reserved).

use serde::{Deserialize, Serialize};
use wrapt_core::{ErrorCode, FieldError, HasErrorCode, Version};

/// The problem extension that carries [`ThreadsError::reason`].
pub const REASON_EXTENSION: &str = "reason";

/// Failures of the Threads service. Messages name rules and keys, never thread content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadsError {
    /// Missing or unreadable thread, including a hidden one.
    #[error("thread not found")]
    NotFound,
    /// The caller can read the thread but may not perform the operation.
    #[error("not allowed to do this to the thread")]
    Forbidden,
    /// The expected version is stale.
    #[error("version conflict (current version is {current})")]
    VersionConflict {
        /// The current version, disclosed only for a readable thread.
        current: Version,
    },
    /// An agent omitted its expected version.
    #[error("an If-Match version is required")]
    PreconditionRequired,
    /// Field validation errors with JSON pointers.
    #[error("invalid input ({} problem(s))", .0.len())]
    Invalid(Vec<FieldError>),
    /// A state conflict, such as an operation that the thread's status does not allow.
    #[error("{0}")]
    Conflict(String),
    /// The module kill switch (`threads.enabled`) is off.
    #[error("The threads module is turned off.")]
    Disabled,
    /// A store or platform dependency failed.
    #[error("the threads store is unavailable")]
    Unavailable,
    /// The agent (Codex) is not enabled. 422, reason `agent_unavailable`.
    #[error("the agent is not available")]
    AgentUnavailable,
    /// The sandbox reported uncommitted changes and `force` was not set. 409.
    #[error("the workspace has uncommitted changes")]
    UncommittedChanges,
    /// No seat bucket can serve the new owner. 409, reason `no_eligible_seat`.
    #[error("no eligible seat for this person")]
    NoEligibleSeat,
    /// The call named an old sandbox generation. 409, reason `stale_generation`.
    #[error("stale sandbox generation")]
    StaleGeneration,
    /// The call named a lease that moved on. 410 on the internal API, reason `lease_moved`.
    #[error("the seat lease moved")]
    LeaseMoved,
    /// A previous holder's credential scrub is unconfirmed. 409, reason `scrub_pending`.
    #[error("the previous holder's credential has not been scrubbed yet")]
    ScrubPending,
    /// `[threads] seat_key` is not configured. 503, reason `seat_store_unconfigured`.
    #[error("the seat store is not configured")]
    SeatStoreUnconfigured,
    /// The person's agents are frozen. 403, reason `agents_frozen`.
    #[error("agents are frozen for this person")]
    AgentsFrozen,
    /// Another live project has this name. 409, reason `project_name_taken`.
    #[error("a project with this name exists")]
    ProjectNameTaken,
    /// The thread was asked to start in an archived project. 409 `project.archived`.
    #[error("the project was archived")]
    ProjectArchived,
    /// The request needs a project and names none. 422 `project.required`.
    #[error("a project is required")]
    ProjectRequired,
    /// Threads is switched off in the project. 404 `project.module_disabled`.
    #[error("the threads module is disabled in this project")]
    ProjectModuleDisabled,
    /// The project is archived already. 409, reason `project_archived`.
    #[error("the project is archived already")]
    ProjectAlreadyArchived,
    /// Another live library skill has this name. 409, reason `skill_name_taken`.
    #[error("a skill with this name exists")]
    SkillNameTaken,
    /// The bucket has a live lease. 409, reason `bucket_in_use`.
    #[error("the bucket is in use")]
    BucketInUse,
    /// The plugin content a thread was started with was purged, so it cannot be resumed with it.
    /// 409, reason `harness_content_gone`.
    #[error("the plugin content this thread was started with was removed")]
    HarnessContentGone,
    /// The plugin content a thread would start with is too large for one binding message. Names
    /// the plugins. 409, reason `harness_content_too_large`.
    #[error("the plugin content for this thread is too large to deliver: {0}")]
    HarnessContentTooLarge(String),
    /// The action needs a sign-in from the last 15 minutes (ADR-0009). 403 `step_up_required`.
    #[error("a recent sign-in is required")]
    StepUpRequired,
    /// No runner profile is chosen or enabled, so a sandbox cannot start (ADR-0117 section 5).
    /// 409, reason `runner_unconfigured`; the pointer is Admin > Runners.
    #[error("no runner is configured; choose one in Admin > Runners")]
    RunnerUnconfigured,
    /// The profile is held by another live control plane. 409 `runner_owned` (internal API).
    #[error("the runner profile is owned by another control plane")]
    RunnerOwned,
    /// The call named a lease epoch older than the profile's. 409 `stale_epoch` (internal API).
    #[error("stale runner epoch")]
    StaleEpoch,
    /// The backend identity of a profile changed while sandboxes reference it. 409
    /// `runner_identity_changed`.
    #[error("the runner profile's backend identity changed")]
    RunnerIdentityChanged,
    /// The caller may not use the named runner profile. 403 `runner_not_allowed`.
    #[error("this runner profile is not available to you")]
    RunnerNotAllowed,
    /// A shared runner on an instance with several people is enabled only with an
    /// acknowledgement. 409, reason `acknowledgement_required`.
    #[error("enabling a shared runner needs an acknowledgement")]
    AcknowledgementRequired,
    /// A `host` runner profile was created, enabled or announced while the server's
    /// configuration file does not enable `[runners.host]` (OS4d, prohibition 1). 409, reason
    /// `host_runner_disabled`.
    #[error("the host runner is not enabled in the server configuration file")]
    HostRunnerDisabled,
    /// The code does not match the one the machine shows, or it expired (OV4b). 422, reason
    /// `pairing_code_invalid`. Never says which.
    #[error("the pairing code was not accepted; check the code the machine shows")]
    PairingCodeInvalid,
    /// Pairing is not set up on this instance, or the installer inputs are missing (OV4b). 503,
    /// reason `pairing_unavailable`; the text says which setting is missing.
    #[error("{0}")]
    PairingUnavailable(String),
    /// The machine could not be reached or did not speak the pairing protocol (OV4b). 502,
    /// reason `machine_unreachable`.
    #[error("the machine could not be reached at that address")]
    MachineUnreachable,
    /// The machine speaks only the OV4b pairing protocol and cannot take the link (OV4c). 422,
    /// reason `runner_update_required`.
    #[error("Update this runner, then pair it again")]
    RunnerUpdateRequired,
    /// A paired machine reported kind `host` (OV4b, ADR-0057). 422, reason `paired_host_refused`.
    #[error("a paired machine cannot run threads on its host; use Docker or Lima")]
    PairedHostRefused,
    /// A paired machine reported a kind other than `docker` (OV4b). 422, reason
    /// `paired_kind_refused`.
    #[error("a paired machine can serve only Docker or Lima runners")]
    PairedKindRefused,
    /// The confirmed fingerprint is not the recorded one (OV4b). 409, reason
    /// `fingerprint_mismatch`.
    #[error("the fingerprint does not match the one recorded for this pairing")]
    FingerprintMismatch,
    /// The pairing is not pending (OV4b). 409, reason `pairing_not_pending`.
    #[error("the pairing is not waiting for confirmation")]
    PairingNotPending,
    /// The runner's pairing is not confirmed yet (OV4b). 409, reason `runner_unconfirmed`.
    #[error("the runner's machine has not been confirmed yet")]
    RunnerUnconfirmed,
    /// The calling account may not act for this runner profile (bound to others, or unbound and
    /// not claimable by this caller; OV4b). 403, reason `runner_not_bound`; the text names the
    /// profile.
    #[error("this control-plane account is not bound to the runner profile {0:?}")]
    RunnerNotBound(String),
    /// The pairing token is unknown, expired or used with another key (OV4b). 401, reason
    /// `pairing_token_invalid`.
    #[error("the pairing token was not accepted")]
    PairingTokenInvalid,
    /// Too many attempts (OV4b). 429, code `rate_limited`; the retry hint is in `Retry-After`.
    #[error("too many attempts; try again in {retry_after_secs} seconds")]
    RateLimited {
        /// How long until one more attempt is allowed.
        retry_after_secs: u64,
    },
    /// The runner profile is disabled, so it cannot be drained (OV4e). 409, reason
    /// `runner_not_enabled`.
    #[error("the runner is turned off")]
    RunnerNotEnabled,
    /// The runner profile was unpaired (retired) and can no longer be used or changed (OV4e).
    /// 409, reason `runner_retired`.
    #[error("the runner was unpaired")]
    RunnerRetired,
    /// The managed local runner has its own switch and cannot be unpaired (OV4e). 409, reason
    /// `runner_managed`.
    #[error("the managed local runner has its own switch; it cannot be unpaired")]
    RunnerManaged,
    /// The thread does not wait for its runner, so it cannot be continued elsewhere (OV4e).
    /// 409, reason `not_waiting_for_runner`.
    #[error("the thread is not waiting for its runner")]
    NotWaitingForRunner,
    /// Threads still run on the runner, so it cannot be unpaired (OV4e). 409, reason
    /// `runner_in_use`.
    #[error("Drain it first: {} running", threads_running(*.running))]
    RunnerInUse {
        /// How many threads run on it now.
        running: i64,
    },
    /// `company_account` was chosen as who pays for AI while no active organization seat exists
    /// (OV5d). 409, reason `no_organization_seat`.
    #[error("the company account needs an active organization seat in the pool")]
    NoOrganizationSeat,
    /// The choice exists but cannot be picked yet (`bring_your_own` before OV5e). 409, reason
    /// `not_available_yet`.
    #[error("this choice is not available yet")]
    NotAvailableYet,
    /// Creating servers at a cloud provider is not set up on this instance (OV4d). 503, reason
    /// `cloud_unavailable`; the text says what is missing, in plain words.
    #[error("{0}")]
    CloudUnavailable(String),
    /// Wrapt has no stable address a new server could dial (OV4d). 409, reason
    /// `stable_address_needed`.
    #[error("Needs Wrapt on a server with its own address")]
    StableAddressNeeded,
    /// The cloud account does not exist or is not connected any more (OV4d). 409, reason
    /// `cloud_connection_missing`.
    #[error("That cloud account is not connected")]
    CloudConnectionMissing,
    /// The cloud account is another person's own (OV4d). 403, reason
    /// `cloud_connection_not_yours`.
    #[error("That cloud account belongs to someone else")]
    CloudConnectionNotYours,
    /// The cloud account's grant is gone: it must be connected again (OV4d). 409, reason
    /// `cloud_reauth_needed`.
    #[error("The cloud account must be connected again")]
    CloudReauthNeeded,
    /// The cloud provider refused the request (OV4d). 422, reason `cloud_refused`; the text is
    /// the provider's own message.
    #[error("{0}")]
    CloudRefused(String),
    /// The cloud provider is limiting requests (OV4d). 429, reason `cloud_rate_limited`.
    #[error("The cloud provider is limiting requests; try again in a minute")]
    CloudRateLimited,
    /// The cloud provider could not be reached (OV4d). 502, reason `cloud_unreachable`.
    #[error("The cloud provider could not be reached")]
    CloudUnreachable,
    /// The server still holds work, so it cannot be destroyed (OV4d). 409, reason
    /// `server_in_use`; the check is the problem's `check` member.
    #[error("The server still holds work")]
    ServerInUse(Box<crate::ServerDestroyCheck>),
    /// The server is in a state that does not allow the action (OV4d). 409, reason
    /// `server_state`.
    #[error("The server is not in a state that allows this")]
    ServerState,
    /// The machine hosts Wrapt, so its server cannot be destroyed and its runner cannot be
    /// unpaired (OV4g2). 409, reason `runner_server_home`.
    #[error("This server runs Wrapt. Move Wrapt elsewhere first.")]
    RunnerServerHome,
    /// The thread's machine runs an image (or a control plane) without the capability the change
    /// needs (threads-composer E6). 409, reason `guest_outdated`.
    #[error("Restart the thread on a newer machine image to use this.")]
    GuestOutdated,
}

fn threads_running(n: i64) -> String {
    if n == 1 {
        "1 thread is".to_owned()
    } else {
        format!("{n} threads are")
    }
}

impl ThreadsError {
    /// The stable machine string for the Threads-specific outcomes, `None` for generic ones.
    #[must_use]
    pub const fn reason(&self) -> Option<&'static str> {
        match self {
            Self::AgentUnavailable => Some("agent_unavailable"),
            Self::UncommittedChanges => Some("uncommitted_changes"),
            Self::NoEligibleSeat => Some("no_eligible_seat"),
            Self::StaleGeneration => Some("stale_generation"),
            Self::LeaseMoved => Some("lease_moved"),
            Self::ScrubPending => Some("scrub_pending"),
            Self::SeatStoreUnconfigured => Some("seat_store_unconfigured"),
            Self::AgentsFrozen => Some("agents_frozen"),
            Self::BucketInUse => Some("bucket_in_use"),
            Self::ProjectNameTaken => Some("project_name_taken"),
            Self::SkillNameTaken => Some("skill_name_taken"),
            Self::HarnessContentGone => Some("harness_content_gone"),
            Self::HarnessContentTooLarge(_) => Some("harness_content_too_large"),
            Self::ProjectArchived | Self::ProjectAlreadyArchived => Some("project_archived"),
            Self::RunnerUnconfigured => Some("runner_unconfigured"),
            Self::RunnerOwned => Some("runner_owned"),
            Self::StaleEpoch => Some("stale_epoch"),
            Self::RunnerIdentityChanged => Some("runner_identity_changed"),
            Self::RunnerNotAllowed => Some("runner_not_allowed"),
            Self::AcknowledgementRequired => Some("acknowledgement_required"),
            Self::HostRunnerDisabled => Some("host_runner_disabled"),
            Self::PairingCodeInvalid => Some("pairing_code_invalid"),
            Self::PairingUnavailable(_) => Some("pairing_unavailable"),
            Self::MachineUnreachable => Some("machine_unreachable"),
            Self::RunnerUpdateRequired => Some("runner_update_required"),
            Self::PairedHostRefused => Some("paired_host_refused"),
            Self::PairedKindRefused => Some("paired_kind_refused"),
            Self::FingerprintMismatch => Some("fingerprint_mismatch"),
            Self::PairingNotPending => Some("pairing_not_pending"),
            Self::RunnerUnconfirmed => Some("runner_unconfirmed"),
            Self::RunnerNotBound(_) => Some("runner_not_bound"),
            Self::PairingTokenInvalid => Some("pairing_token_invalid"),
            Self::RunnerNotEnabled => Some("runner_not_enabled"),
            Self::RunnerRetired => Some("runner_retired"),
            Self::RunnerManaged => Some("runner_managed"),
            Self::RunnerInUse { .. } => Some("runner_in_use"),
            Self::NotWaitingForRunner => Some("not_waiting_for_runner"),
            Self::NoOrganizationSeat => Some("no_organization_seat"),
            Self::NotAvailableYet => Some("not_available_yet"),
            Self::CloudUnavailable(_) => Some("cloud_unavailable"),
            Self::StableAddressNeeded => Some("stable_address_needed"),
            Self::CloudConnectionMissing => Some("cloud_connection_missing"),
            Self::CloudConnectionNotYours => Some("cloud_connection_not_yours"),
            Self::CloudReauthNeeded => Some("cloud_reauth_needed"),
            Self::CloudRefused(_) => Some("cloud_refused"),
            Self::CloudRateLimited => Some("cloud_rate_limited"),
            Self::CloudUnreachable => Some("cloud_unreachable"),
            Self::ServerInUse(_) => Some("server_in_use"),
            Self::ServerState => Some("server_state"),
            Self::RunnerServerHome => Some("runner_server_home"),
            Self::GuestOutdated => Some("guest_outdated"),
            _ => None,
        }
    }
}

impl HasErrorCode for ThreadsError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::NotFound => ErrorCode::NotFound,
            Self::Forbidden
            | Self::AgentsFrozen
            | Self::RunnerNotAllowed
            | Self::RunnerNotBound(_)
            | Self::CloudConnectionNotYours => ErrorCode::Forbidden,
            Self::StepUpRequired => ErrorCode::StepUpRequired,
            Self::VersionConflict { .. } => ErrorCode::VersionConflict,
            Self::PreconditionRequired => ErrorCode::PreconditionRequired,
            Self::Invalid(_)
            | Self::AgentUnavailable
            | Self::PairingCodeInvalid
            | Self::RunnerUpdateRequired
            | Self::PairedHostRefused
            | Self::PairedKindRefused
            | Self::CloudRefused(_) => ErrorCode::ValidationFailed,
            Self::PairingTokenInvalid => ErrorCode::Unauthenticated,
            Self::RateLimited { .. } | Self::CloudRateLimited => ErrorCode::RateLimited,
            Self::ProjectArchived => ErrorCode::ProjectArchived,
            Self::ProjectRequired => ErrorCode::ProjectRequired,
            Self::ProjectModuleDisabled => ErrorCode::ProjectModuleDisabled,
            Self::Conflict(_)
            | Self::UncommittedChanges
            | Self::NoEligibleSeat
            | Self::StaleGeneration
            | Self::LeaseMoved
            | Self::ScrubPending
            | Self::BucketInUse
            | Self::ProjectNameTaken
            | Self::SkillNameTaken
            | Self::HarnessContentGone
            | Self::HarnessContentTooLarge(_)
            | Self::ProjectAlreadyArchived
            | Self::RunnerUnconfigured
            | Self::RunnerOwned
            | Self::StaleEpoch
            | Self::RunnerIdentityChanged
            | Self::AcknowledgementRequired
            | Self::HostRunnerDisabled
            | Self::FingerprintMismatch
            | Self::PairingNotPending
            | Self::RunnerUnconfirmed
            | Self::RunnerNotEnabled
            | Self::RunnerRetired
            | Self::RunnerManaged
            | Self::NotWaitingForRunner
            | Self::RunnerInUse { .. }
            | Self::NoOrganizationSeat
            | Self::NotAvailableYet
            | Self::StableAddressNeeded
            | Self::CloudConnectionMissing
            | Self::CloudReauthNeeded
            | Self::ServerInUse(_)
            | Self::ServerState
            | Self::RunnerServerHome
            | Self::GuestOutdated => ErrorCode::Conflict,
            Self::Disabled
            | Self::Unavailable
            | Self::SeatStoreUnconfigured
            | Self::PairingUnavailable(_)
            | Self::CloudUnavailable(_)
            | Self::CloudUnreachable
            | Self::MachineUnreachable => ErrorCode::ServiceUnavailable,
        }
    }
}
