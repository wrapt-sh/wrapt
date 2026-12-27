//! The `wrapt-agent.v1` wire types: routes, the home capability, install states and status,
//! the stable reason codes, the header allow-list of the move forward, and the spool request
//! the agent writes and the root helper reads (plan D1, D3, D4).

use serde::{Deserialize, Serialize};

use super::grant::SignedGrant;

/// `GET`: the home capability.
pub const ROUTE_HOME: &str = "/agent/v1/home";
/// `POST`: a signed install grant.
pub const ROUTE_HOME_INSTALLS: &str = "/agent/v1/home/installs";
/// `GET {ROUTE_HOME_INSTALLS}/{grant}`: one install's status.
pub const ROUTE_HOME_INSTALL_PREFIX: &str = "/agent/v1/home/installs/";
/// `POST`: a signed remove grant.
pub const ROUTE_HOME_REMOVALS: &str = "/agent/v1/home/removals";
/// Any method: forwarded to the new local Wrapt's move routes.
pub const MOVE_PREFIX: &str = "/agent/v1/move/";

/// The status path of install `grant`.
#[must_use]
pub fn install_status_path(grant: &str) -> String {
    format!("{ROUTE_HOME_INSTALL_PREFIX}{grant}")
}

/// The grant id of an install status path: exactly one non-empty segment after the prefix.
#[must_use]
pub fn parse_install_status_path(path: &str) -> Option<&str> {
    let id = path.strip_prefix(ROUTE_HOME_INSTALL_PREFIX)?;
    (!id.is_empty() && !id.contains(['/', '?', '#'])).then_some(id)
}

/// The request headers a move forward may carry (lower case): the content headers and the
/// `wrapt-move.v1` headers (`wrapt-relocation-api`'s `HEADER_*`; this crate is a pure
/// protocol library and does not depend on it).
pub const MOVE_FORWARD_HEADERS: &[&str] = &[
    "content-type",
    "content-length",
    "x-wrapt-move-receive",
    "x-wrapt-move-seq",
    "x-wrapt-move-mac",
    "x-wrapt-move-nonce",
    "x-wrapt-move-answer-mac",
];

/// The headers of `headers` that a move forward may carry; every other one is dropped.
#[must_use]
pub fn move_forward_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(name, _)| {
            MOVE_FORWARD_HEADERS
                .iter()
                .any(|allowed| name.eq_ignore_ascii_case(allowed))
        })
        .cloned()
        .collect()
}

/// Every stable code the agent answers with: why a machine cannot host Wrapt (D3), why a grant
/// is refused (D2) and why an install step failed (D4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HomeReason {
    /// The runner is Lima or Kubernetes.
    Kind,
    /// The machine was installed without `--home`.
    NotOffered,
    /// Not Ubuntu 24.04.
    NotLinux,
    /// The root helper's units are not installed.
    NoHelper,
    /// Docker does not use the containerd image store.
    ImageStore,
    /// No Docker Compose 2.35 or newer.
    ComposeMissing,
    /// Something listens on TCP 80, 443, 8080 or 8090.
    PortsBusy,
    /// A Wrapt stack already exists that no journal entry owns.
    AlreadyInstalled,
    /// The grant's signature does not verify.
    GrantSignature,
    /// The grant names another pairing.
    GrantPairing,
    /// The grant names another machine key.
    GrantFingerprint,
    /// The grant is outside its time window.
    GrantExpired,
    /// The grant was spent already.
    GrantUsed,
    /// A field does not parse.
    GrantInvalid,
    /// An image repository is not the machine's allowed one.
    ImageNotAllowed,
    /// The server image has no `wrapt` program.
    ImageWithoutCli,
    /// `docker pull` failed.
    PullFailed,
    /// The stack did not start.
    StartFailed,
    /// The firewall rule could not be added.
    PortFailed,
    /// The stack never became ready.
    NotReady,
    /// The install was interrupted and ran out of time.
    Interrupted,
    /// A removal was refused.
    RemoveRefused,
}

impl HomeReason {
    /// The stable code (the serde form).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Kind => "kind",
            Self::NotOffered => "not_offered",
            Self::NotLinux => "not_linux",
            Self::NoHelper => "no_helper",
            Self::ImageStore => "image_store",
            Self::ComposeMissing => "compose_missing",
            Self::PortsBusy => "ports_busy",
            Self::AlreadyInstalled => "already_installed",
            Self::GrantSignature => "grant_signature",
            Self::GrantPairing => "grant_pairing",
            Self::GrantFingerprint => "grant_fingerprint",
            Self::GrantExpired => "grant_expired",
            Self::GrantUsed => "grant_used",
            Self::GrantInvalid => "grant_invalid",
            Self::ImageNotAllowed => "image_not_allowed",
            Self::ImageWithoutCli => "image_without_cli",
            Self::PullFailed => "pull_failed",
            Self::StartFailed => "start_failed",
            Self::PortFailed => "port_failed",
            Self::NotReady => "not_ready",
            Self::Interrupted => "interrupted",
            Self::RemoveRefused => "remove_refused",
        }
    }
}

/// The answer of `GET /agent/v1/home`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "CapabilityRepr", into = "CapabilityRepr")]
pub enum HomeCapability {
    /// The machine can host Wrapt.
    Available {
        /// The machine's `SHA256:…` key fingerprint.
        fingerprint: String,
        /// The operating system, for example `ubuntu-24.04`.
        os: String,
        /// The runner kind, for example `docker`.
        kind: String,
    },
    /// It cannot, for one reason.
    Unavailable {
        /// Why.
        reason: HomeReason,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CapabilityRepr {
    available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<HomeReason>,
}

impl From<HomeCapability> for CapabilityRepr {
    fn from(value: HomeCapability) -> Self {
        match value {
            HomeCapability::Available {
                fingerprint,
                os,
                kind,
            } => Self {
                available: true,
                fingerprint: Some(fingerprint),
                os: Some(os),
                kind: Some(kind),
                reason: None,
            },
            HomeCapability::Unavailable { reason } => Self {
                available: false,
                fingerprint: None,
                os: None,
                kind: None,
                reason: Some(reason),
            },
        }
    }
}

impl TryFrom<CapabilityRepr> for HomeCapability {
    type Error = &'static str;

    fn try_from(value: CapabilityRepr) -> Result<Self, Self::Error> {
        if value.available {
            match (value.fingerprint, value.os, value.kind) {
                (Some(fingerprint), Some(os), Some(kind)) => Ok(Self::Available {
                    fingerprint,
                    os,
                    kind,
                }),
                _ => Err("an available capability needs fingerprint, os and kind"),
            }
        } else {
            value
                .reason
                .map(|reason| Self::Unavailable { reason })
                .ok_or("an unavailable capability needs a reason")
        }
    }
}

/// Where an install is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallState {
    /// Accepted, not started.
    Queued,
    /// Re-checking the machine.
    Checking,
    /// Pulling the images.
    Pulling,
    /// Starting the stack.
    Starting,
    /// Opening the firewall port.
    OpeningPort,
    /// The stack answers.
    Ready,
    /// The install ended; `reason` says why.
    Failed,
}

/// The answer of `GET /agent/v1/home/installs/{grant}`. Never carries a secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallStatus {
    /// The install's grant id.
    pub grant: String,
    /// Where it is.
    pub state: InstallState,
    /// For `failed` (and refusals): the stable code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<HomeReason>,
    /// One line of words for people; never repeats a secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// The most a spool request file may hold.
pub const SPOOL_MAX: usize = 16 * 1024;

/// The file the agent writes to the spool and the root helper reads: the signed grant exactly
/// as received.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpoolRequest {
    /// The grant and its signature.
    pub signed: SignedGrant,
}

/// Why a spool request cannot be written or read.
#[derive(Debug, thiserror::Error)]
pub enum SpoolError {
    /// The request is larger than [`SPOOL_MAX`].
    #[error("the spool request is too large")]
    TooLarge,
    /// The bytes are not a spool request.
    #[error("not a spool request")]
    Invalid,
}

impl SpoolRequest {
    /// The file's bytes.
    ///
    /// # Errors
    /// [`SpoolError::TooLarge`] over [`SPOOL_MAX`].
    pub fn to_bytes(&self) -> Result<Vec<u8>, SpoolError> {
        let bytes = serde_json::to_vec(self).map_err(|_| SpoolError::Invalid)?;
        if bytes.len() > SPOOL_MAX {
            return Err(SpoolError::TooLarge);
        }
        Ok(bytes)
    }

    /// Parses a file's bytes.
    ///
    /// # Errors
    /// [`SpoolError::TooLarge`] or [`SpoolError::Invalid`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, SpoolError> {
        if bytes.len() > SPOOL_MAX {
            return Err(SpoolError::TooLarge);
        }
        serde_json::from_slice(bytes).map_err(|_| SpoolError::Invalid)
    }
}
