//! Runner profiles on the internal API (OS4b, ADR-0117 section 5): what a control plane
//! announces about its provider and what the core answers about a profile.

use serde::{Deserialize, Serialize};
use wrapt_core::Timestamp;

use super::SeatSecret;

/// `POST /sandbox/runners/{name}:announce`: a control plane tells the core what backs the profile
/// it serves. The core creates the implicit `default` profile from it when no row exists, records
/// the backend identity the first time and refuses a later announce that carries another
/// identity (`409 runner_identity_changed`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunnerAnnounce {
    /// The provider kind: `docker` or `k8s`.
    pub kind: String,
    /// The declared Capabilities v2, as the runner API serializes them.
    #[serde(default)]
    pub capabilities: serde_json::Value,
    /// Derived by the control plane from the live provider: the Docker daemon id, or the
    /// cluster plus namespace. Never client configuration.
    pub backend_identity: String,
}

/// `POST /sandbox/runners/{name}:rebind` (OV3, ADR-0125 section 9 M2): the managed local runner's
/// one move from `host:<hostname>` to `host-key:SHA256:<fingerprint>`. Internal, not in OpenAPI.
/// The core accepts it only from the account `threads.local_runner` records, for the profile that
/// setting owns, while `incarnation` holds the profile's unexpired lease; every other case is
/// `409 runner_identity_changed` and writes nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerRebind {
    /// The recorded identity, `host:<hostname>`.
    pub from: String,
    /// The new identity, `host-key:SHA256:<fingerprint>`.
    pub to: String,
    /// The calling controller's process incarnation id: the lease holder.
    pub incarnation: String,
}

/// `POST /sandbox/runners/{name}:release` (ADR-0117 section 5, a paired runner after a restart):
/// the machine of a paired runner says that the earlier owners of its state folder have ended and
/// that no provider call of theirs is in flight. Internal, not in OpenAPI.
///
/// The core releases the lease only when one of `ended` holds it, and only when that owner has not
/// renewed it since the calling process took the lock of the state folder. Both times are of the
/// core's clock, so it does not matter how long a request takes. A process that has no time of the
/// core yet asks once without `locked_at`; nothing is released then, and the answer tells it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerRelease {
    /// The calling controller's process incarnation id: the owner that waits for the lease.
    pub incarnation: String,
    /// The incarnation ids of the controllers that have ended.
    pub ended: Vec<String>,
    /// When the calling process took the lock, and never later than it really did: a
    /// [`RunnerReleased::now`] less the time from the lock to the arrival of that answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked_at: Option<Timestamp>,
}

/// Whether `host` is the Docker daemon of the runner's own computer: the socket the installer sets
/// up. Any other address (TCP, a virtual machine's socket, a forwarded one) can lead to a daemon
/// that goes on when the computer restarts, so a [`RunnerRelease`] proves nothing for it.
#[must_use]
pub fn is_own_docker(host: &str) -> bool {
    matches!(
        host.strip_prefix("unix://").unwrap_or(host),
        "/var/run/docker.sock" | "/run/docker.sock"
    )
}

/// The answer to a [`RunnerRelease`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerReleased {
    /// The core's clock when it took the request.
    pub now: Timestamp,
    /// The lease is free: the next poll of any bound owner takes it over.
    pub released: bool,
    /// The lease can be released this much later, when it has run out by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_ms: Option<u64>,
}

/// A profile as the control plane sees it: no secret value, only reference names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunnerProfileView {
    /// The profile name.
    pub name: String,
    /// The provider kind.
    pub kind: String,
    /// The non-secret configuration.
    pub config: serde_json::Value,
    /// Controller-local reference names (an environment variable or a file under the control
    /// plane's secrets directory); never values.
    pub secret_refs: serde_json::Value,
    /// The declared Capabilities v2.
    pub capabilities: serde_json::Value,
    /// The recorded backend identity, when one is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_identity: Option<String>,
    /// Whether new sandboxes may start on it.
    pub enabled: bool,
    /// Created by an announce, not by an admin.
    pub implicit: bool,
    /// `shared` or `isolated`, derived from the kind and capabilities.
    pub cross_thread: String,
    /// A shared profile that serves several people without an acknowledgement (grandfathered).
    #[serde(default)]
    pub acknowledgement_missing: bool,
    /// The current lease epoch, when a lease exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
    /// The row version.
    pub version: i64,
}

/// Query of `GET /sandbox/runners/{name}/secrets/{secret}`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RunnerSecretQuery {
    /// The controller's process incarnation id, as in the commands poll. Without it the owner is
    /// the legacy `legacy:<account>`.
    #[serde(default)]
    pub owner: Option<String>,
}

/// The answer of `GET /sandbox/runners/{name}/secrets/{secret}` (`Cache-Control: no-store`): the
/// value of a secret the profile references as `store:{secret}`. The value is written on purpose
/// (delivering it is the point); `Debug` is redacted. Never log it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunnerSecretDelivery {
    /// The secret.
    pub value: SeatSecret,
}

impl RunnerSecretDelivery {
    /// Wraps a value.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self {
            value: SeatSecret::new(value),
        }
    }
}
