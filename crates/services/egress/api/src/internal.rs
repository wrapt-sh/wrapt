//! The internal sandbox API between the core and the egress tier (AG3 plan D8): route paths and
//! DTOs. These routes exist only on the sandbox listener and are not in the public OpenAPI.
//!
//! Secrets (the agent token, the credentials) never appear in `Debug` output.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::IpAddr;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::policy::{DenyReason, EffectivePolicy};

/// `GET`: the directory of bound sandboxes and their effective policies.
pub const DIRECTORY_PATH: &str = "/api/internal/sandbox/egress";
/// `GET`: the session for one sandbox; the path parameter is `{id}`.
pub const SESSION_PATH: &str = "/api/internal/sandbox/{id}/session";
/// `POST`: a batch of egress records, with an `Idempotency-Key` header.
pub const RECORDS_PATH: &str = "/api/internal/sandbox/egress/records";
/// The most records one batch may carry.
pub const MAX_RECORDS_PER_BATCH: usize = 500;

/// The concrete session path for `sandbox`.
#[must_use]
pub fn session_path(sandbox: &str) -> String {
    SESSION_PATH.replace("{id}", sandbox)
}

/// Integrations a sandbox may use through the egress tier, decided per sandbox by its provider.
///
/// The grant is a set of credential ids (OS7d-1): the id of each harness credential the sandbox
/// may use through a named route.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Integrations {
    /// The credential ids granted, harness-qualified.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub credentials: BTreeSet<String>,
}

impl Integrations {
    /// The grant of a set of credential ids.
    #[must_use]
    pub fn from_credentials(credentials: BTreeSet<String>) -> Self {
        Self { credentials }
    }

    /// Whether the credential `id` is granted.
    #[must_use]
    pub fn grants(&self, id: &str) -> bool {
        self.credentials.contains(id)
    }
}

/// One sandbox as the directory describes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxEgress {
    /// The sandbox id.
    pub sandbox: String,
    /// The subject the sandbox acts for (a thread key or a loop run reference).
    pub subject: String,
    /// The source addresses bound to the sandbox.
    pub addresses: Vec<IpAddr>,
    /// The sandbox's effective policy.
    pub policy: EffectivePolicy,
    /// What it may reach beyond the internet.
    pub integrations: Integrations,
}

/// `GET /api/internal/sandbox/egress`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryResponse {
    /// Every bound sandbox.
    pub sandboxes: Vec<SandboxEgress>,
    /// When the core built this answer.
    pub generated_at: Timestamp,
}

/// The sandbox the token is bound to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Confirmation {
    /// The sandbox id.
    pub sandbox: String,
}

/// A credential carried in a session, for a named route.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteCredential {
    /// The secret token.
    pub token: String,
}

impl fmt::Debug for RouteCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RouteCredential")
            .field("token", &"[redacted]")
            .finish()
    }
}

/// `GET /api/internal/sandbox/{id}/session`. Never logged, never cached by intermediaries.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionResponse {
    /// The grant the token belongs to; the egress tier stamps it on the records it reports.
    pub grant_id: String,
    /// The opaque agent token the egress tier injects.
    pub token: String,
    /// When the token expires.
    pub expires_at: Timestamp,
    /// The agent epoch.
    pub epoch: u32,
    /// The sandbox binding.
    pub cnf: Confirmation,
    /// The write policies as stored.
    pub policies: serde_json::Value,
    /// Toolset ids.
    pub toolsets: Vec<String>,
    /// The subject the sandbox acts for.
    pub subject: String,
    /// Credentials by id for the named routes (OS7d-1); omitted when empty. The core does not
    /// deliver any yet, so every named route stays inert.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub credentials: BTreeMap<String, RouteCredential>,
}

impl fmt::Debug for SessionResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionResponse")
            .field("grant_id", &self.grant_id)
            .field("token", &"[redacted]")
            .field("expires_at", &self.expires_at)
            .field("epoch", &self.epoch)
            .field("cnf", &self.cnf)
            .field("policies", &self.policies)
            .field("toolsets", &self.toolsets)
            .field("subject", &self.subject)
            .field("credentials", &self.credentials)
            .finish()
    }
}

/// Which path a record describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    /// A CONNECT tunnel.
    Connect,
    /// Plain-HTTP forwarding.
    Http,
    /// A named injecting route, which puts a credential on the request.
    Credential,
    /// The `mcp.` injecting route.
    Mcp,
    /// `internet.fetch` in the core.
    Fetch,
}

impl Channel {
    /// The wire and log name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Connect => "connect",
            Self::Http => "http",
            Self::Credential => "credential",
            Self::Mcp => "mcp",
            Self::Fetch => "fetch",
        }
    }
}

/// Whether the request was let through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Allowed.
    Allow,
    /// Denied.
    Deny,
}

/// One connection or request, as the egress tier reports it. Never holds paths, headers or
/// credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressRecord {
    /// A stable id (UUIDv7) minted once when the egress tier creates the record and kept across
    /// every retry of its batch. It becomes the denial's `id`, so providers can deduplicate.
    pub id: String,
    /// The sandbox id.
    pub sandbox: String,
    /// The subject the sandbox acts for.
    pub subject: String,
    /// The grant of the sandbox's cached session when the connection was authorized. The core
    /// attributes the record to this grant's actor, not to whoever holds the sandbox id by the
    /// time the buffered record arrives. Absent when no session was cached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_id: Option<String>,
    /// The path.
    pub channel: Channel,
    /// The target host.
    pub host: String,
    /// The target port.
    pub port: u16,
    /// The outcome.
    pub decision: Verdict,
    /// The reason: a [`DenyReason`] name, or one of the tier's own (`policy_withdrawn`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Bytes sent upstream.
    pub bytes_up: u64,
    /// Bytes received from upstream.
    pub bytes_down: u64,
    /// How long it lasted.
    pub duration_ms: u64,
    /// When it started.
    pub at: Timestamp,
}

impl EgressRecord {
    /// Stamps the grant the connection was authorized under.
    #[must_use]
    pub fn with_grant_id(mut self, grant_id: Option<String>) -> Self {
        self.grant_id = grant_id;
        self
    }

    /// Sets the reason from a policy denial.
    #[must_use]
    pub fn with_deny_reason(mut self, reason: DenyReason) -> Self {
        self.reason = Some(reason.as_str().to_owned());
        self
    }
}

/// A batch was larger than [`MAX_RECORDS_PER_BATCH`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a batch holds at most {MAX_RECORDS_PER_BATCH} records, got {0}")]
pub struct BatchTooLarge(pub usize);

/// `POST /api/internal/sandbox/egress/records`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RecordBatch {
    /// The records, at most [`MAX_RECORDS_PER_BATCH`].
    pub records: Vec<EgressRecord>,
}

impl RecordBatch {
    /// Checks the size limit.
    ///
    /// # Errors
    ///
    /// [`BatchTooLarge`] above [`MAX_RECORDS_PER_BATCH`].
    pub fn validate(&self) -> Result<(), BatchTooLarge> {
        if self.records.len() > MAX_RECORDS_PER_BATCH {
            return Err(BatchTooLarge(self.records.len()));
        }
        Ok(())
    }
}

/// A denial handed to the owning module (`threads.egress.denied`, the chat card).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressDenial {
    /// The record's stable id. Delivery is at-least-once: a provider that fails the same batch
    /// is retried, so providers deduplicate by this id.
    pub id: String,
    /// The sandbox id.
    pub sandbox: String,
    /// The subject the sandbox acts for.
    pub subject: String,
    /// The path.
    pub channel: Channel,
    /// The target host.
    pub host: String,
    /// The target port.
    pub port: u16,
    /// Why.
    pub reason: String,
    /// When.
    pub at: Timestamp,
}

impl From<&EgressRecord> for Option<EgressDenial> {
    fn from(r: &EgressRecord) -> Self {
        (r.decision == Verdict::Deny).then(|| EgressDenial {
            id: r.id.clone(),
            sandbox: r.sandbox.clone(),
            subject: r.subject.clone(),
            channel: r.channel,
            host: r.host.clone(),
            port: r.port,
            reason: r.reason.clone().unwrap_or_default(),
            at: r.at,
        })
    }
}
