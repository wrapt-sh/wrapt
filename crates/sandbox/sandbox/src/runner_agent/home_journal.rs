//! The agent's install journal (OV4g2 plan D4a): `<state>/home/installs/<grant>.json` holds the
//! accepted grant and the agent's view. Its existence is what makes a grant spent for the agent;
//! it is written durably before the spool request and before the answer.
//!
//! Every write of this module goes through [`write_state`], which holds the runner state lock
//! ([`Paths::lock_state`]) around the durable write, as every other write of the agent's state
//! does. The guard is held only for the write itself, never across an `.await`, and the module
//! never takes it while already holding it.

use std::{
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use wrapt_runner_link::agent::{GrantOp, HomeGrant, SignedGrant};

use super::state::Paths;
use crate::home::journal as helper;

/// Where an accepted grant is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryState {
    /// Accepted; the helper has not taken it in yet (the driver keeps writing the spool request).
    Accepted,
    /// The helper's journal holds it.
    Handed,
    /// The grant ran out before the helper took it in; nothing was started.
    Expired,
}

/// The agent's entry of one accepted grant. Holds the whole grant (and so the setup hash): it is
/// `0600` in the agent's private state directory and never answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentEntry {
    /// The grant id.
    pub grant: String,
    /// `install` or `remove`.
    pub op: GrantOp,
    /// For `remove`: the install it targets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install: Option<String>,
    /// For `install`: the domain the stack answers on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// When the grant stops being valid for the helper (Unix seconds, with the skew).
    pub valid_until: i64,
    /// The grant as received: what the spool request carries.
    pub signed: SignedGrant,
    /// Where it is.
    pub state: EntryState,
    /// Unix seconds the agent accepted it.
    pub accepted_at: i64,
    /// A successful move commit went through this machine for this install: a removal is refused.
    #[serde(default)]
    pub commit_forwarded: bool,
    /// Unix seconds the Wrapt this machine hosted told the runner, on the loopback dial to this
    /// very install, that it moved away (OV4g4 D1a): the machine's stack is left behind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_at: Option<i64>,
}

impl AgentEntry {
    /// A fresh entry for a verified grant.
    #[must_use]
    pub fn accepted(signed: &SignedGrant, grant: &HomeGrant, now: i64) -> Self {
        Self {
            grant: grant.grant.clone(),
            op: grant.op,
            install: grant.install.clone(),
            domain: grant.domain.clone(),
            valid_until: grant
                .expires_at
                .saturating_add(wrapt_runner_link::agent::GRANT_SKEW_SECS),
            signed: signed.clone(),
            state: EntryState::Accepted,
            accepted_at: now,
            commit_forwarded: false,
            left_at: None,
        }
    }
}

/// `<state>/home/installs`.
#[must_use]
pub fn dir(state: &Path) -> PathBuf {
    state.join("home").join("installs")
}

/// `<state>/home/installs/<grant>.json`; `None` for an id that is not a UUID.
#[must_use]
pub fn path(state: &Path, grant: &str) -> Option<PathBuf> {
    helper::valid_grant_id(grant).then(|| dir(state).join(format!("{grant}.json")))
}

/// Whether the agent holds `grant`: it is spent.
#[must_use]
pub fn exists(state: &Path, grant: &str) -> bool {
    path(state, grant).is_some_and(|p| p.exists())
}

/// The entry of `grant`.
#[must_use]
pub fn read(state: &Path, grant: &str) -> Option<AgentEntry> {
    serde_json::from_slice(&std::fs::read(path(state, grant)?).ok()?).ok()
}

/// Every entry, oldest first.
#[must_use]
pub fn list(state: &Path) -> Vec<AgentEntry> {
    let Ok(entries) = std::fs::read_dir(dir(state)) else {
        return Vec::new();
    };
    let mut all: Vec<AgentEntry> = entries
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok())
        .collect();
    all.sort_by(|a, b| (a.accepted_at, &a.grant).cmp(&(b.accepted_at, &b.grant)));
    all
}

/// The one function every agent state write of the home routes goes through: durable (temporary
/// file, fsync, rename, fsync of the directory), `0600`, under the runner state lock.
///
/// # Errors
/// The I/O error.
pub fn write_state(paths: &Paths, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let _state = paths.lock_state();
    if let Some(parent) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }
    helper::write_durable(path, bytes, 0o600)
}

/// Writes `entry` durably.
///
/// # Errors
/// The I/O error, or a grant id that is not a file name.
pub fn write(paths: &Paths, state: &Path, entry: &AgentEntry) -> std::io::Result<()> {
    let path = path(state, &entry.grant).ok_or_else(|| std::io::Error::other("not a grant id"))?;
    let bytes = serde_json::to_vec(entry).map_err(std::io::Error::other)?;
    write_state(paths, &path, &bytes)
}
