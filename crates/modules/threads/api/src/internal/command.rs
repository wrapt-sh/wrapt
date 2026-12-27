//! The long-polled desired-state commands.

use serde::{Deserialize, Serialize};

use super::binding::{RepoSpec, ThreadBinding};
use super::state::MachineInfo;
use crate::{ImageChannel, SandboxDesiredState, SandboxSize, SandboxState};

/// Query of `GET /sandbox/commands`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandsQuery {
    /// How long to hold the request open when nothing differs, for example `20s`. The server
    /// caps it at [`crate::internal::MAX_WAIT_SECONDS`]; absent means answer immediately.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<String>,
    /// The `cursor` of the previous response. Only changes after it wake the poll; a poll
    /// without it returns everything that differs now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    /// The profiles the caller serves, comma separated (`default,lima`); the feed returns only
    /// their sandboxes (OS4b). Absent is the legacy shape: the profile `default`, owned by the
    /// calling service account without fencing. (A comma list, not a repeated key: the query
    /// decoder does not read repeated keys.)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    /// The caller's unique process incarnation id. Present: fenced ownership with an epoch.
    /// Absent: the legacy mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
}

impl CommandsQuery {
    /// The named profiles, in order, without blanks; empty when none is named.
    #[must_use]
    pub fn runners(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for name in self.runner.as_deref().unwrap_or("").split(',') {
            let name = name.trim();
            if !name.is_empty() && !out.iter().any(|n| n == name) {
                out.push(name.to_owned());
            }
        }
        out
    }

    /// The requested wait in whole seconds (`20s` and `20` both read as 20), capped at
    /// [`crate::internal::MAX_WAIT_SECONDS`]; 0 when absent or unreadable.
    #[must_use]
    pub fn wait_seconds(&self) -> u64 {
        let Some(text) = self.wait.as_deref() else {
            return 0;
        };
        let digits = text.strip_suffix('s').unwrap_or(text);
        digits
            .parse::<u64>()
            .map_or(0, |n| n.min(super::MAX_WAIT_SECONDS))
    }
}

/// One sandbox whose desired state differs from its state: what the control plane must do.
///
/// The control plane converges the sandbox to `desired` (claim, create workspace, attach, ...),
/// reports each transition with [`crate::internal::StateReport`] carrying this `generation`, and
/// re-polls. A newer generation supersedes a command in flight.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SandboxCommand {
    /// The sandbox id, `th-12`.
    pub sandbox: String,
    /// The thread key, `TH-12`.
    pub thread: String,
    /// The generation to act for and to name in every report.
    pub generation: u64,
    /// Where the sandbox must get to.
    pub desired: SandboxDesiredState,
    /// What the core believes the sandbox is now.
    pub state: SandboxState,
    /// The highest attempt already reported for the current transition (0 when none).
    pub attempt: u64,
    /// VM size to claim.
    pub size: SandboxSize,
    /// Image channel to boot.
    pub image_channel: ImageChannel,
    /// The workspace volume, when one exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_ref: Option<String>,
    /// The snapshot, when one exists (cold resume restores from it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_ref: Option<String>,
    /// The machine as last reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineInfo>,
    /// The repositories to clone, with branches.
    pub repos: Vec<RepoSpec>,
    /// The binding to write to `/run/wrapt/thread.json`; present when `desired` is `running`.
    /// Fetch it again with `GET /sandbox/{id}/binding` after a long transition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<ThreadBinding>,
    /// The runner profile the sandbox is pinned to (OS4b). Absent from an older core; read as
    /// `default`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    /// How many active people are members of the instance (OS4d, ADR-0117 section 4). The core
    /// fills it only for a sandbox on a `host` runner, which refuses a shared server without
    /// it. Additive: absent from an older core, and every other runner ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_members: Option<u32>,
}

/// The answer of `GET /sandbox/commands` when something differs. `204` (no body) means nothing
/// differed within the wait; poll again with the same `after`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandsResponse {
    /// The sandboxes to converge.
    pub commands: Vec<SandboxCommand>,
    /// Opaque cursor; pass it as `after` on the next poll.
    pub cursor: String,
    /// The lease epoch of each profile the poll named (OS4b). A poll that acquires or changes
    /// a lease is answered at once with these, even when no command differs; the control plane
    /// stamps the epoch on every report.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub epochs: std::collections::BTreeMap<String, u64>,
    /// The profiles of the poll that were unpaired (OV4e): the core left them out of the lease
    /// renewal and of `commands`. A control plane stops serving them. Additive: absent when none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retired: Vec<String>,
}
