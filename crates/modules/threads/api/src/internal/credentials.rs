//! Credential delivery to the control plane: the thread's Wrapt agent token the
//! owner's own credentials for the services the thread's harnesses declare, and, when the Wrapt
//! GitHub App covers the thread's repositories, a GitHub installation token.
//!
//! The VM is a regular dev machine with internet access: no egress
//! tier injects tokens on its behalf, so threadd gets them from the core through the control
//! plane and presents them itself.

use serde::{Deserialize, Serialize};
use wrapt_core::Timestamp;

use super::SeatSecret;

/// Query of `GET /sandbox/{id}/credentials`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialsQuery {
    /// The sandbox generation; stale -> `409 stale_generation`.
    pub generation: u64,
}

/// The thread's agent token (`hrn_agt_...`), minted for the thread's live grant.
///
/// The token is short-lived. Re-fetch at `refresh_after` (half the token's lifetime) or after a
/// `401` from the platform; every fetch mints a new token for the same grant.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentCredential {
    /// The agent grant the token belongs to (`grant_...`); constant across re-fetches.
    pub grant_id: String,
    /// The token. Secret; see [`SandboxCredentials`] for how to hold it.
    pub token: SeatSecret,
    /// When the token stops working.
    pub expires_at: Timestamp,
    /// When to fetch the next one: half the token's lifetime from now.
    pub refresh_after: Timestamp,
}

/// One credential delivered by a harness declaration (OS7d-1, ADR-0121 P6): the person's own
/// credential for `provider`, with the environment names the harness declared for its fields.
/// The key of [`SandboxCredentials::credentials`] is the harness-qualified id `<harness>.<id>`
/// of the plugin that declared it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliveredCredential {
    /// The provider whose connection the credential came from.
    pub provider: String,
    /// The token. Secret.
    pub token: SeatSecret,
    /// The provider API base URL of the connection the credential belongs to. Not a secret.
    pub base_url: String,
    /// Environment variable name to the credential field (`token` or `base_url`) that fills it,
    /// as the harness declared it. Names only; the values are `token` and `base_url`.
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, String>,
}

/// The GitHub installation token of a thread (ADR-0055 G2), read-only on the Wrapt side and
/// scoped by the Wrapt GitHub App to the thread's repositories.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GithubCredential {
    /// The installation token. Secret.
    pub token: SeatSecret,
    /// When the token stops working (one hour after minting).
    pub expires_at: Timestamp,
    /// When to fetch the next one: half the token's lifetime from now.
    pub refresh_after: Timestamp,
    /// The repositories (`owner/name`) the token covers.
    pub repositories: Vec<String>,
}

/// `GET /sandbox/{id}/credentials?generation=`: what threadd needs to talk to Wrapt, GitHub and
/// the services the thread's harnesses use.
///
/// # Handling (binding for the control plane and threadd)
///
/// * Keep every token (agent, harness and GitHub) **in memory or on tmpfs only**. Never write
///   them to the workspace volume or into a snapshot, never log them, never put them in `thread.json`, an environment file
///   on disk, a git config or shell history.
/// * Re-fetch at the earlier of `agent.refresh_after` and `github.refresh_after`, or on a `401`.
///   Drop all of them on `scrub_credentials` and `stop`.
/// * The answer is `Cache-Control: no-store` and every delivery is audited as
///   `threads.credentials.delivered` (no secret in the row).
///
/// # Errors
///
/// `409 stale_generation`; `409 scrub_pending` (retryable: the thread's owner changed while the
/// key was being chosen, so nothing was delivered; the guest keeps what it has and asks again);
/// `404` for an unknown sandbox; `410 grant_revoked` when the thread has
/// no live grant (suspended, stopped, finished, agents frozen, not yet admitted). The module
/// being off is `503`.
///
/// `credentials` (OS7d-1) lists every credential the thread's pinned harnesses declare and its owner
/// has, by harness-qualified id, with the environment names to fill; a loop run gets
/// only those whose provider its version declares. `409 credential_conflict` when two of them fill the same
/// environment variable.
///
/// `github` is `null` (present, not omitted) when no GitHub App is
/// configured, none of the thread's repositories is covered, or minting failed: threadd then
/// proceeds anonymously (public repositories still clone). `github_denied` lists the thread's
/// repositories no installation covers, whether or not a token was issued for the others.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxCredentials {
    /// The agent token.
    pub agent: AgentCredential,
    /// The GitHub installation token, if the App covers any of the thread's repositories.
    #[serde(default)]
    pub github: Option<GithubCredential>,
    /// The thread's repositories the Wrapt GitHub App cannot access.
    #[serde(default)]
    pub github_denied: Vec<String>,
    /// D3: the thread's public repositories that stay read-only because its classification is
    /// restricted (ADR-0057 control 6): no GitHub token that can write to them is delivered. The
    /// guest tells the agent they are read-only. Omitted when empty, so the previous wire is
    /// unchanged for an unrestricted thread; absent parses as empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub github_public_read_only: Vec<String>,
    /// Every credential the thread's pinned harnesses declare and its owner has, by
    /// harness-qualified id (OS7d-1). Omitted when empty, so the previous wire is unchanged for a thread
    /// that has none.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub credentials: std::collections::BTreeMap<String, DeliveredCredential>,
}
