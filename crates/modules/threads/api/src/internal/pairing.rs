//! The unauthenticated runner-pairing routes of the sandbox listener (OV4b,
//! D4): a machine that holds a one-time token claims a pairing, and a machine with a pairing asks
//! for its state. Neither carries a bearer token (the machine has none until an admin confirms
//! its key fingerprint); the Ed25519 signatures of `wrapt_runner_pairing` prove who is calling,
//! and TLS to `core_url` is the replay protection.
//!
//! | Route | Body -> result |
//! |---|---|
//! | `POST /runner-pairing/v1/claim` | `wrapt_runner_pairing::ClaimRequest` -> [`PairingClaimResponse`] |
//! | `POST /runner-pairing/v1/status` | `wrapt_runner_pairing::StatusRequest` -> `wrapt_runner_pairing::StatusResponse` (`Cache-Control: no-store`) |

use serde::{Deserialize, Serialize};

/// `POST {core_url}/api/internal/runner-pairing/v1/claim`, relative to `/api/internal`.
pub const CLAIM_PATH: &str = "/runner-pairing/v1/claim";
/// `POST {core_url}/api/internal/runner-pairing/v1/status`, relative to `/api/internal`.
pub const STATUS_PATH: &str = "/runner-pairing/v1/status";
/// `GET {core_url}/api/internal/runner-link/v1` (`Upgrade: wrapt-link`), relative to
/// `/api/internal`: the link a runner that dials Wrapt opens (OV4c).
pub const RUNNER_LINK_PATH: &str = "/runner-link/v1";

/// The three full paths a runner calls on `core_url` before or outside the link: the claim, the
/// status and the link. A proxy in front of a server Wrapt routes exactly these to the sandbox
/// listener (OV4g-P D1).
#[must_use]
pub fn runner_proxy_paths() -> [String; 3] {
    [
        format!("{}{CLAIM_PATH}", super::paths::PREFIX),
        format!("{}{STATUS_PATH}", super::paths::PREFIX),
        format!("{}{RUNNER_LINK_PATH}", super::paths::PREFIX),
    ]
}

/// The answer to a claim: the pairing the machine polls with `status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingClaimResponse {
    /// The pairing id (a UUID).
    pub pairing_id: String,
    /// `pending` for a new pairing; a repeated claim answers the pairing's state.
    pub state: String,
    /// OV4c: present only when the machine's signed metadata reports link versions. An OV4b
    /// machine never sees the field, so its answer is byte-identical to before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<PairingClaimLink>,
}

/// The link a claimed pairing uses (OV4c D5): the machine pins `wrapt_key` and dials Wrapt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingClaimLink {
    /// Always `runner_dials` for a token claim.
    pub direction: String,
    /// Wrapt's link public key, an OpenSSH line.
    pub wrapt_key: String,
}

/// The error codes of the pairing routes. The wire string is [`PairingErrorCode::as_str`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PairingErrorCode {
    /// 401 `pairing_token_invalid`: unknown, expired or already used by another key; or a claim
    /// whose signature, protocol or timestamp does not verify.
    PairingTokenInvalid,
    /// 401 `pairing_signature_invalid`: a status request whose signature or timestamp does not
    /// verify against the pairing's recorded key.
    PairingSignatureInvalid,
    /// 404 `unknown_pairing`: no such pairing (never recorded, or the id is not one).
    UnknownPairing,
    /// 409 `runner_unconfirmed`: the pairing is confirmed state-wise but delivery is not ready;
    /// the machine asks again.
    RunnerUnconfirmed,
    /// 422 `validation_failed`: a malformed body or metadata.
    InvalidRequest,
    /// 422 `paired_host_refused`: the machine reports kind `host`.
    PairedHostRefused,
    /// 422 `paired_kind_refused`: the machine reports a kind other than `docker`.
    PairedKindRefused,
    /// 409 `runner_identity_changed`: the machine's backend differs from the adopted profile's.
    RunnerIdentityChanged,
    /// 409 `conflict`: the profile name is taken.
    Conflict,
    /// 429 `rate_limited`.
    RateLimited,
    /// 503 `pairing_unavailable` / `service_unavailable`.
    Unavailable,
}

impl PairingErrorCode {
    /// The stable `code` string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PairingTokenInvalid => "pairing_token_invalid",
            Self::PairingSignatureInvalid => "pairing_signature_invalid",
            Self::UnknownPairing => "unknown_pairing",
            Self::RunnerUnconfirmed => "runner_unconfirmed",
            Self::InvalidRequest => "validation_failed",
            Self::PairedHostRefused => "paired_host_refused",
            Self::PairedKindRefused => "paired_kind_refused",
            Self::RunnerIdentityChanged => "runner_identity_changed",
            Self::Conflict => "conflict",
            Self::RateLimited => "rate_limited",
            Self::Unavailable => "service_unavailable",
        }
    }

    /// The HTTP status.
    #[must_use]
    pub const fn status(self) -> u16 {
        match self {
            Self::PairingTokenInvalid | Self::PairingSignatureInvalid => 401,
            Self::UnknownPairing => 404,
            Self::RunnerUnconfirmed | Self::RunnerIdentityChanged | Self::Conflict => 409,
            Self::InvalidRequest | Self::PairedHostRefused | Self::PairedKindRefused => 422,
            Self::RateLimited => 429,
            Self::Unavailable => 503,
        }
    }
}

/// The RFC 9457 body of a pairing route error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingProblem {
    /// `/problems/<code>`.
    #[serde(rename = "type")]
    pub type_: String,
    /// Short summary.
    pub title: String,
    /// HTTP status.
    pub status: u16,
    /// The stable code.
    pub code: String,
    /// What was wrong; never quotes a token, a code or a key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl PairingProblem {
    /// A problem for `code` with an optional detail.
    #[must_use]
    pub fn new(code: PairingErrorCode, detail: Option<String>) -> Self {
        Self {
            type_: format!("/problems/{}", code.as_str()),
            title: code.as_str().replace('_', " "),
            status: code.status(),
            code: code.as_str().to_owned(),
            detail,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_runner_proxy_paths_are_the_claim_the_status_and_the_link() {
        assert_eq!(RUNNER_LINK_PATH, "/runner-link/v1");
        assert_eq!(
            runner_proxy_paths(),
            [
                "/api/internal/runner-pairing/v1/claim",
                "/api/internal/runner-pairing/v1/status",
                "/api/internal/runner-link/v1",
            ]
        );
    }
}
