//! Seat delivery, credential write-back and limit reports. Every call here is fenced by the
//! sandbox generation **and** the lease fence.

use std::fmt;

use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use wrapt_core::Timestamp;

use crate::{CredentialId, CredentialType, LeaseId};

/// A secret on the wire. `Debug` is redacted and there is no `Display`; serialization writes
/// the secret on purpose, because delivering it is the point of [`SeatDelivery`] and
/// [`WriteBack`]. Never log a value of this type or a body that contains one.
#[derive(Clone)]
pub struct SeatSecret(SecretString);

impl SeatSecret {
    /// Wraps a secret.
    #[must_use]
    pub fn new(secret: impl Into<String>) -> Self {
        Self(SecretString::from(secret.into()))
    }

    /// The secret itself. Call sites should be few and never log the result.
    #[must_use]
    pub fn expose(&self) -> &str {
        self.0.expose_secret()
    }
}

impl fmt::Debug for SeatSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SeatSecret(<redacted>)")
    }
}

impl Serialize for SeatSecret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.0.expose_secret())
    }
}

impl<'de> Deserialize<'de> for SeatSecret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(|s| Self(SecretString::from(s)))
    }
}

/// Query of `GET /sandbox/{id}/seat`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatQuery {
    /// The sandbox generation; stale -> `409 stale_generation`.
    pub generation: u64,
    /// The lease fence from the binding; stale -> `410 lease_moved`.
    pub fence: u64,
}

/// `GET /sandbox/{id}/seat?generation=&fence=`: the credential leased to this sandbox.
///
/// Sent with `Cache-Control: no-store`, never logged, audited as `threads.seat.delivered`
/// without content. Answers `410 lease_moved` for a stale fence and `409 scrub_pending` while a
/// previous holder's scrub is unconfirmed (retry after a few seconds). Threadd keeps the secret
/// in memory (Claude) or on tmpfs (Codex) and removes it on `scrub_credentials` and `stop`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeatDelivery {
    /// The lease.
    pub lease_id: LeaseId,
    /// The lease fence.
    pub fence: u64,
    /// The credential.
    pub credential_id: CredentialId,
    /// What kind of secret it is.
    pub credential_type: CredentialType,
    /// The secret: a Claude OAuth token, or the text of a Codex `auth.json`.
    pub secret: SeatSecret,
    /// The credential's login revision: raised each time an administrator stores a new login,
    /// never by a write-back (ADR-0054, 2026-12-09). threadd keeps one shared Codex file per
    /// login on a host runner and sends the revision back with its write-backs. Additive: `0`
    /// from an older core.
    #[serde(default)]
    pub login_revision: u64,
}

/// `POST /sandbox/credentials/{id}:writeBack`: a refreshed credential (Codex rotates refresh
/// tokens). Accepted only from the sandbox that holds that credential's live lease, with the
/// matching generation and fence (`410 lease_moved` otherwise); the core re-seals it. Flush the
/// write-back before the machine is detached.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteBack {
    /// The sandbox sending it.
    pub sandbox: String,
    /// The sandbox generation.
    pub generation: u64,
    /// The lease fence.
    pub fence: u64,
    /// The refreshed credential text.
    pub content: SeatSecret,
    /// The login revision of the delivery the content descends from; a write-back of an older
    /// login than the stored one changes nothing (`stored: false`). Additive: absent from an
    /// older guest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_revision: Option<u64>,
}

/// The answer to a [`WriteBack`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteBackAck {
    /// The credential that was updated.
    pub credential_id: CredentialId,
    /// True when it was stored (false when the content was identical).
    pub stored: bool,
}

/// What a [`LimitReport`] says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitSignal {
    /// The provider refused with a rate limit: the bucket cools until `resets_at`.
    LimitHit,
    /// A meter reading; changes no state except the window meters.
    WindowReport,
}

/// `POST /sandbox/{id}/limits`: a rate-limit hit or a window reading from the driver.
///
/// A `limit_hit` marks the bucket `cooling` until `resets_at` (one hour when absent) and tries
/// another eligible bucket (the thread then receives `restart_driver`); with none the thread
/// waits for capacity. A stale `lease_fence` answers `410 lease_moved` and never cools the
/// replacement bucket.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LimitReport {
    /// The sandbox generation; stale -> `409 stale_generation`.
    pub generation: u64,
    /// The fence of the lease the driver was using.
    pub lease_fence: u64,
    /// Limit hit or window reading.
    pub signal: LimitSignal,
    /// When the limit resets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<Timestamp>,
    /// Use of the five-hour window, 0-100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub five_hour_pct: Option<f64>,
    /// Use of the weekly window, 0-100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly_pct: Option<f64>,
}

/// The answer to a [`LimitReport`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LimitAck {
    /// The bucket is now cooling.
    pub cooling: bool,
    /// The thread got a new lease (a `restart_driver` command follows).
    pub rotated: bool,
    /// When the thread resumes if it has to wait for capacity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_until: Option<Timestamp>,
}
