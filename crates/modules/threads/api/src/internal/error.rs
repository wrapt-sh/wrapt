//! Errors of the internal API: stable `code`s with fixed HTTP statuses, as problem documents.

use serde::{Deserialize, Serialize};

/// The error codes of the internal API. The wire string is [`InternalErrorCode::as_str`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InternalErrorCode {
    /// 403: the caller is not a listed control-plane service account (or the module is off).
    Forbidden,
    /// 404: no such sandbox, credential or command.
    NotFound,
    /// 409 `stale_generation`: the call named an old sandbox generation. Nothing changed.
    StaleGeneration,
    /// 409 `scrub_pending`: a previous holder's credential scrub is unconfirmed, or the thread's owner
    /// changed while credentials were being prepared; retry later.
    ScrubPending,
    /// 409 `runner_owned`: the profile is held by another live control plane (OS4b).
    RunnerOwned,
    /// 409 `stale_epoch`: the report names a lease epoch older than the profile's, or names none
    /// for a profile a fenced owner has held (OS4b). Nothing changed; stop and re-poll.
    StaleEpoch,
    /// 409 `runner_identity_changed`: the announced backend identity differs from the recorded
    /// one while sandboxes reference the profile (OS4b).
    RunnerIdentityChanged,
    /// 409 `runner_retired`: the profile was unpaired (OV4e). Stop serving it; no retry helps.
    RunnerRetired,
    /// 410 `lease_moved`: the call named a lease fence that is no longer the live one.
    LeaseMoved,
    /// 410 `grant_revoked`: the sandbox's agent grant is revoked, expired, from an old epoch or
    /// not issued (the thread is suspended or stopped, or agents are frozen). Do not retry; the
    /// next `credentials` call after a resume succeeds.
    GrantRevoked,
    /// 409 `credential_conflict`: two credentials the thread's harnesses declare map to the same
    /// environment variable, so delivering both would let one overwrite the other. Nothing was
    /// delivered; the detail names the variable and the credentials, never a value.
    CredentialConflict,
    /// 410 `harness_content_gone`: the plugin content the thread was started with (pinned) was
    /// purged. Do not retry; start a new thread.
    HarnessContentGone,
    /// 403 `runner_unconfirmed`: the caller is a paired runner's account whose key fingerprint
    /// no admin has confirmed yet (OV4b). Every route refuses it.
    RunnerUnconfirmed,
    /// 403 `runner_key_changed`: a paired runner's request is signed by another key than the one
    /// recorded at pairing (OV4b). The machine must pair again.
    RunnerKeyChanged,
    /// 401 `runner_proof_invalid`: a paired runner's request carries no valid
    /// `Wrapt-Runner-Proof` (OV4b).
    RunnerProofInvalid,
    /// 403 `runner_not_bound`: the account is not bound to the profile the call names (bound to
    /// others, or unbound and not claimable by this caller; a paired runner's account never
    /// claims). The problem names the profile in `profile`; a controller that serves several
    /// profiles drops that one and keeps the others (OV4b, plan D6).
    RunnerNotBound,
    /// 422 `paired_host_refused`: a paired runner's account announced kind `host` (OV4b).
    PairedHostRefused,
    /// 422 `paired_kind_refused`: a paired runner's account announced a kind other than
    /// `docker` (OV4b).
    PairedKindRefused,
    /// 422: the body is well formed JSON but breaks a rule.
    InvalidRequest,
    /// 409 `sandbox_terminated`: the sandbox is terminated; no tunnel identity is issued for it
    /// (OV4c D9).
    SandboxTerminated,
    /// 503 `tunnel_unavailable`: the core has no tunnel CA to issue identities with
    /// (`[threads.pairing] tunnel_ca_dir` is unset or does not load). The control plane
    /// installs no tunnel and keeps working; the console is unavailable on that runner
    /// (OV4c D9).
    TunnelUnavailable,
    /// 428: a `POST` came without `Idempotency-Key`.
    IdempotencyKeyRequired,
    /// 503: the module is turned off, or the seat store is not configured.
    Unavailable,
}

impl InternalErrorCode {
    /// Every code.
    pub const ALL: &'static [Self] = &[
        Self::Forbidden,
        Self::NotFound,
        Self::StaleGeneration,
        Self::ScrubPending,
        Self::RunnerOwned,
        Self::StaleEpoch,
        Self::RunnerIdentityChanged,
        Self::RunnerRetired,
        Self::LeaseMoved,
        Self::GrantRevoked,
        Self::HarnessContentGone,
        Self::CredentialConflict,
        Self::RunnerUnconfirmed,
        Self::RunnerKeyChanged,
        Self::RunnerProofInvalid,
        Self::RunnerNotBound,
        Self::PairedHostRefused,
        Self::PairedKindRefused,
        Self::InvalidRequest,
        Self::IdempotencyKeyRequired,
        Self::SandboxTerminated,
        Self::TunnelUnavailable,
        Self::Unavailable,
    ];

    /// The stable `code` string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Forbidden => "forbidden",
            Self::NotFound => "not_found",
            Self::StaleGeneration => "stale_generation",
            Self::ScrubPending => "scrub_pending",
            Self::RunnerOwned => "runner_owned",
            Self::StaleEpoch => "stale_epoch",
            Self::RunnerIdentityChanged => "runner_identity_changed",
            Self::RunnerRetired => "runner_retired",
            Self::LeaseMoved => "lease_moved",
            Self::GrantRevoked => "grant_revoked",
            Self::HarnessContentGone => "harness_content_gone",
            Self::CredentialConflict => "credential_conflict",
            Self::RunnerUnconfirmed => "runner_unconfirmed",
            Self::RunnerKeyChanged => "runner_key_changed",
            Self::RunnerProofInvalid => "runner_proof_invalid",
            Self::RunnerNotBound => "runner_not_bound",
            Self::PairedHostRefused => "paired_host_refused",
            Self::PairedKindRefused => "paired_kind_refused",
            Self::InvalidRequest => "validation_failed",
            Self::IdempotencyKeyRequired => "precondition_required",
            Self::SandboxTerminated => "sandbox_terminated",
            Self::TunnelUnavailable => "tunnel_unavailable",
            Self::Unavailable => "service_unavailable",
        }
    }

    /// The HTTP status.
    #[must_use]
    pub const fn status(self) -> u16 {
        match self {
            Self::Forbidden
            | Self::RunnerUnconfirmed
            | Self::RunnerKeyChanged
            | Self::RunnerNotBound => 403,
            Self::RunnerProofInvalid => 401,
            Self::NotFound => 404,
            Self::StaleGeneration
            | Self::ScrubPending
            | Self::RunnerOwned
            | Self::StaleEpoch
            | Self::CredentialConflict
            | Self::RunnerRetired
            | Self::SandboxTerminated
            | Self::RunnerIdentityChanged => 409,
            Self::LeaseMoved | Self::GrantRevoked | Self::HarnessContentGone => 410,
            Self::InvalidRequest | Self::PairedHostRefused | Self::PairedKindRefused => 422,
            Self::IdempotencyKeyRequired => 428,
            Self::TunnelUnavailable | Self::Unavailable => 503,
        }
    }

    /// Whether a client should retry the same call later (only `scrub_pending`; a stale
    /// generation or lease means re-read the commands, not retry).
    #[must_use]
    pub const fn retry_later(self) -> bool {
        matches!(self, Self::ScrubPending | Self::Unavailable)
    }
}

/// The RFC 9457 body of an internal error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InternalProblem {
    /// `/problems/<code>`.
    #[serde(rename = "type")]
    pub type_: String,
    /// Short summary.
    pub title: String,
    /// HTTP status.
    pub status: u16,
    /// The stable code.
    pub code: String,
    /// What was wrong; never quotes content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The runner profile the error is about (`runner_not_bound`): the one the caller must stop
    /// serving. Additive; absent from every other problem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
}

impl InternalProblem {
    /// A problem for `code` with an optional detail.
    #[must_use]
    pub fn new(code: InternalErrorCode, detail: Option<String>) -> Self {
        Self {
            type_: format!("/problems/{}", code.as_str()),
            title: code.as_str().replace('_', " "),
            status: code.status(),
            code: code.as_str().to_owned(),
            detail,
            profile: None,
        }
    }

    /// The same problem naming a runner profile.
    #[must_use]
    pub fn with_profile(mut self, profile: impl Into<String>) -> Self {
        self.profile = Some(profile.into());
        self
    }
}
