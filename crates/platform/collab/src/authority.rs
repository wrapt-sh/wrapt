//! [`CollabAuthority`]: who may do what to a document. The module implements it over its own
//! access rules (roles, visibility, data classes); the runtime never reads those tables.

use std::collections::HashMap;

use async_trait::async_trait;
use tokio::sync::broadcast;
use uuid::Uuid;
use wrapt_core::principal::Principal;
use wrapt_db::Tx;

use crate::error::CollabError;

/// The document id the runtime works with (UUIDv7 of the module's document row).
pub type DocId = Uuid;

/// What an operation needs on a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// Reading the document.
    Read,
    /// Changing it (a role of editor or above, the module switch on, and the principal's own
    /// write policy: scopes, data class, agent ceiling).
    Write,
}

/// Why a document's session must end (the `closed` control message).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClosedReason {
    /// The document does not exist or cannot be read.
    NotFound,
    /// The user lost access.
    Removed,
    /// The document was trashed.
    Trashed,
    /// The module is turned off.
    Disabled,
    /// Not now, try again later: the server is over its memory budget, or cannot learn who the
    /// caller is at this moment.
    Capacity,
    /// A frame could not be applied: the client rejoins and resyncs.
    Resync,
}

impl ClosedReason {
    /// The wire name of the `closed` control message.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::Removed => "removed",
            Self::Trashed => "trashed",
            Self::Disabled => "disabled",
            Self::Capacity => "capacity",
            Self::Resync => "resync",
        }
    }
}

/// What a principal may do on a document that is open to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocAccess {
    /// The effective role, as the module names it (informational: the runtime only forwards it).
    pub role: String,
    /// Whether the principal may write: the module's write decision **and** a role that edits.
    /// The module switch ([`CollabAuthority::enabled`]) is not included.
    pub may_write: bool,
    /// The scope the document belongs to (Notes: its space), so that an
    /// [`AccessEvent::Scope`] for another scope does not re-evaluate this session. `None` when the
    /// module has no scopes: every scope event then counts.
    pub scope: Option<Uuid>,
}

/// The answer for one document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The document is live and readable.
    Open(DocAccess),
    /// The session on it must end, for this reason.
    Closed(ClosedReason),
}

/// Why [`CollabAuthority::authorize_in_tx`] refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AuthzError {
    /// The document does not exist or the caller cannot see it (never reveals which).
    #[error("no such document")]
    NotFound,
    /// The module is switched off for the caller.
    #[error("the module is disabled")]
    Disabled,
    /// The caller may read but not write.
    #[error("forbidden")]
    Forbidden,
    /// The check could not run; nothing was decided.
    #[error("the access check could not run")]
    Unavailable,
}

/// A change of who may access documents, from the module's notification channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessEvent {
    /// The members or settings of a scope (a space, a workspace) changed; payload is its id.
    Scope(Uuid),
    /// One document changed.
    Doc(Uuid),
    /// Everything may have changed (the listener reconnected, or a payload was not understood).
    All,
}

/// Access decisions for one module.
///
/// # Semantics
///
/// * **Snapshot consistency.** [`verdicts`](Self::verdicts) answers a whole batch from one
///   consistent read, in its own short read-only transaction. A document that does not exist has
///   no entry in the map; the runtime treats a missing entry as [`ClosedReason::NotFound`].
/// * **Failure keeps state.** An `Err` from `verdicts` means "unknown": the runtime keeps the
///   session as it was and tries again at the next 10 s re-evaluation. It never closes a session
///   on an error.
/// * **Fencing.** [`authorize_in_tx`](Self::authorize_in_tx) runs **inside** the leader's fenced
///   transaction (the epoch check already passed, the document's write barrier and the request
///   row's claim are held). It must check access and lock the document row (`FOR UPDATE`) in that
///   same transaction, so a role change cannot slip in between the check and the write. It must
///   not commit or roll back `tx`; the runtime does.
#[async_trait]
pub trait CollabAuthority: Send + Sync {
    /// The module switch for `principal` (Notes: the `notes.enabled` setting).
    fn enabled(&self, principal: &Principal) -> bool;

    /// The verdicts of `principal` on `docs`, read in one short read-only transaction.
    ///
    /// # Errors
    /// [`CollabError::Db`] when the check could not run.
    async fn verdicts(
        &self,
        principal: &Principal,
        docs: &[DocId],
    ) -> Result<HashMap<DocId, Verdict>, CollabError>;

    /// Checks `need` for `caller` on `doc` and locks the document row, inside `tx`.
    ///
    /// # Errors
    /// [`AuthzError`]; the runtime rolls `tx` back.
    async fn authorize_in_tx(
        &self,
        tx: &mut Tx,
        caller: &Principal,
        doc: DocId,
        need: Need,
    ) -> Result<(), AuthzError>;

    /// The Postgres `NOTIFY` channel on which the module announces access changes (Notes:
    /// `notes_access`). The runtime `LISTEN`s on it on the leader and re-evaluates open sockets.
    fn access_channel(&self) -> &str;

    /// Reads a notification payload; anything unknown is [`AccessEvent::All`].
    fn parse_notice(&self, payload: &str) -> AccessEvent {
        let _ = payload;
        AccessEvent::All
    }

    /// An in-process bus of role changes, when the module has one besides the channel (a role
    /// re-check bus). `None` when the channel alone is used.
    fn subscribe(&self) -> Option<broadcast::Receiver<AccessEvent>> {
        None
    }
}
