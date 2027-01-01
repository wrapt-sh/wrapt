//! The core's seam with Threads, which owns thread visibility, roles and sandbox incarnations.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::{Ctx, id::UserId};

use crate::claims::{Mode, TicketKind};

/// A user's role on a visible thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadRole {
    /// Current thread owner; the only role that may interact.
    Owner,
    /// Collaborator; watches the console read-only (F2-2).
    Collaborator,
    /// Viewer; output and previews only.
    Viewer,
}

/// Lifecycle of the thread's sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxRunState {
    /// Booting or attaching a machine.
    Starting,
    /// A current machine is ready for streams.
    Ready,
    /// Suspension has begun; streams must close.
    Suspending,
    /// Suspended with no live streams.
    Suspended,
    /// The sandbox is no longer present.
    Gone,
}

/// The current sandbox incarnation as seen by an access lookup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxRef {
    /// Stable sandbox id.
    pub sandbox_id: String,
    /// Current provider machine id; changes on resume.
    pub machine_id: String,
    /// Sandbox lifecycle state.
    pub state: SandboxRunState,
}

/// User-scoped thread access. An invisible or missing thread is represented by `None` instead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadConsole {
    /// Thread's UUID.
    pub thread_id: Uuid,
    /// Canonical thread key.
    pub thread_key: String,
    /// The caller's role.
    pub role: ThreadRole,
    /// The current sandbox, if one exists.
    pub sandbox: Option<SandboxRef>,
    /// Admin freeze: every console, SSH and preview connection is denied.
    pub frozen: bool,
    /// The thread's sandbox runs on this computer's managed local runner (ADR-0117, LC1): its
    /// console is behind the gateway the server supervises there, and it has no SSH. Additive.
    #[serde(default)]
    pub local: bool,
    /// Since when the current machine runs; absent when none does. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_since: Option<jiff::Timestamp>,
}

/// Mirror of the event ACL visibility enum without linking wrapt-events from an API crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AclVisibility {
    /// Visible throughout the organisation (excluding guests).
    Org,
    /// Visible only to the named principals.
    Restricted,
}

/// Field-for-field wire mirror of `wrapt_events::AclSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadAcl {
    /// Organisation-wide or restricted visibility.
    pub visibility: AclVisibility,
    /// Users, groups and membership sets allowed to read the thread.
    pub principals: Vec<Uuid>,
    /// Entity-level data class, including `null` when unset (same as the Events contract).
    pub data_class: Option<String>,
    /// Every class of a thread with two or more (including `data_class`, the first); empty
    /// otherwise, and then absent on the wire (ADR-0009 as built, multi-class entities).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub data_classes: Vec<String>,
}

/// Background sandbox lookup for tunnel fencing, renewal, recordings and previews.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxState {
    /// Stable sandbox id.
    pub sandbox_id: String,
    /// The owning thread's UUID.
    pub thread_id: Uuid,
    /// Canonical thread key.
    pub thread_key: String,
    /// Current provider machine, absent when no machine is attached.
    pub machine_id: Option<String>,
    /// Lifecycle state.
    pub state: SandboxRunState,
    /// Threads is the canonical source of this ACL snapshot.
    pub acl: ThreadAcl,
}

/// A failed access provider lookup; it never turns a provider outage into an authorization.
#[derive(Debug, Clone, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsoleAccessError {
    /// A transient provider failure.
    #[error("console access unavailable: {0}")]
    Unavailable(String),
    /// A bug or unexpected provider failure.
    #[error("console access failed: {0}")]
    Internal(String),
}

/// Implemented by Threads and registered through `AppBuilder::console_access`.
#[wrapt_core::contract]
#[async_trait]
pub trait ConsoleAccess: Send + Sync {
    /// The user's console access, or `None` for a missing or invisible thread (404, never 403).
    ///
    /// # Errors
    /// Returns [`ConsoleAccessError`] when the provider cannot answer.
    async fn access(
        &self,
        cx: &Ctx,
        thread_key: &str,
        user: UserId,
    ) -> Result<Option<ThreadConsole>, ConsoleAccessError>;

    /// Background lookup of the thread, current machine incarnation and thread ACL; no user.
    ///
    /// # Errors
    /// Returns [`ConsoleAccessError`] when the provider cannot answer.
    async fn sandbox(
        &self,
        cx: &Ctx,
        sandbox_id: &str,
    ) -> Result<Option<SandboxState>, ConsoleAccessError>;

    /// Whether `account`, a service account the configuration does not list, is a console
    /// gateway now: the managed local console's account while that runner is on (ADR-0117, LC1).
    /// The kind and the `sandbox:admin` scope are checked by the caller. Default: no.
    fn accepts_gateway(&self, account: Uuid) -> bool {
        let _ = account;
        false
    }
}

/// Default provider until Threads registers its implementation: everything is unknown.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoConsoleAccess;

#[async_trait]
impl ConsoleAccess for NoConsoleAccess {
    async fn access(
        &self,
        _cx: &Ctx,
        _thread_key: &str,
        _user: UserId,
    ) -> Result<Option<ThreadConsole>, ConsoleAccessError> {
        Ok(None)
    }

    async fn sandbox(
        &self,
        _cx: &Ctx,
        _sandbox_id: &str,
    ) -> Result<Option<SandboxState>, ConsoleAccessError> {
        Ok(None)
    }
}

/// Reason no stream may open. Missing sandboxes are represented by `NotRunning(Gone)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum Denial {
    /// Frozen thread, or insufficient mode for SSH.
    #[error("console access forbidden")]
    Forbidden,
    /// Suspension has begun or completed.
    #[error("thread suspended")]
    ThreadSuspended,
    /// No ready sandbox exists.
    #[error("thread not running: {0:?}")]
    NotRunning(SandboxRunState),
}

/// Resolves role/request to a mode, then enforces freeze, SSH and sandbox readiness.
/// Previews accept every visible role. SSH requires an effective interactive mode.
///
/// # Errors
/// Returns [`Denial`] when frozen, when SSH would be read-only, or when the sandbox is not ready.
pub fn decide(
    role: ThreadRole,
    requested: Option<Mode>,
    frozen: bool,
    sandbox: Option<&SandboxRef>,
    kind: TicketKind,
) -> Result<Mode, Denial> {
    let mode = match (role, requested) {
        (ThreadRole::Viewer, _) | (_, Some(Mode::ReadOnly)) => Mode::ReadOnly,
        // F2-2: the machine holds the current owner's credentials, so only the owner writes.
        (ThreadRole::Owner, None | Some(Mode::Interactive)) => Mode::Interactive,
        (ThreadRole::Collaborator, _) => Mode::ReadOnly,
    };
    if frozen || (kind == TicketKind::Ssh && mode != Mode::Interactive) {
        return Err(Denial::Forbidden);
    }
    match sandbox.map_or(SandboxRunState::Gone, |sandbox| sandbox.state) {
        SandboxRunState::Ready => Ok(mode),
        SandboxRunState::Suspending | SandboxRunState::Suspended => Err(Denial::ThreadSuspended),
        state => Err(Denial::NotRunning(state)),
    }
}
