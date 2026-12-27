//! Which runner profiles a cloud server serves (OV4d, plan D7).
//!
//! The association is explicit and monotonic: `threads.cloud_server_member` gets a profile in the
//! transaction that records or confirms a pairing whose key fingerprint **or** backend identity
//! matches one of the server's members, or that is the claim of the server's own token (the first
//! member). Members are never removed: a profile's workspaces and snapshots live with its backend,
//! and an adoption keeps the backend identity by rule (ADR-0125 section 3), so neither a cancelled
//! adoption nor a key rotation moves the work off the server.
//!
//! Everything that can change membership takes the destroy path's locks in its order:
//! the `threads.capacity_quota` lock, then the server row, then (for a claim) its token row. A
//! pairing that matches a server refuses once the server is `destroying`, `destroyed` or
//! `released`. An instance without cloud servers takes none of these locks.

use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_db::Tx;
use wrapt_threads_api::ThreadsError;

use super::repo::{self, ServerRow};
use crate::service::Failure;

/// Whether a server in this state takes no new members.
fn closed(state: &str) -> bool {
    matches!(state, "destroying" | "destroyed" | "released")
}

/// Takes the locks of every server a pairing with this key and backend belongs to (quota, then the
/// server rows by id) and refuses when one of them is closed: a claim of a closed server's own
/// token is `pairing_token_invalid`, any other pairing is `server_state`. Nothing is locked when no
/// server exists. Call it before the token row or any pairing row is locked.
///
/// # Errors
/// `PairingTokenInvalid`, `ServerState`, database errors.
pub(crate) async fn enter(
    tx: &mut Tx,
    fingerprint: &str,
    backend_identity: &str,
    own_token: Option<Uuid>,
) -> Result<Vec<ServerRow>, Failure> {
    if !repo::any(tx).await? {
        return Ok(Vec::new());
    }
    repo::lock_quota(tx).await?;
    let mut rows = Vec::new();
    for id in repo::matching(tx, fingerprint, backend_identity, own_token).await? {
        if let Some(row) = repo::get(tx, id, true).await? {
            rows.push(row);
        }
    }
    if let Some(row) = rows.iter().find(|r| closed(&r.state)) {
        let own = own_token.is_some() && row.token_id == own_token;
        return Err(if own {
            ThreadsError::PairingTokenInvalid
        } else {
            ThreadsError::ServerState
        }
        .into());
    }
    Ok(rows)
}

/// Makes `profile` a member of every server `enter` returned.
///
/// # Errors
/// Database errors.
pub(crate) async fn add(
    tx: &mut Tx,
    servers: &[ServerRow],
    profile: &str,
    fingerprint: &str,
    backend_identity: &str,
    now: Timestamp,
) -> Result<(), Failure> {
    for server in servers {
        repo::add_member(tx, server.id, profile, fingerprint, backend_identity, now).await?;
    }
    Ok(())
}
