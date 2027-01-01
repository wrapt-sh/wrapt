//! Pure lock decisions. Only the supervisor actor applies them.

use serde::{Deserialize, Serialize};

/// A settled single-driver owner (also the shell shim's `driver.json` value).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverMode {
    /// No agent process owns the session.
    None,
    /// The headless SDK driver owns the session.
    Chat,
    /// The console TUI owns the session.
    Console,
}

impl DriverMode {
    /// Stable wire spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Chat => "chat",
            Self::Console => "console",
        }
    }
}

/// Single-driver state, including the target of an in-progress transfer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockState {
    /// No owner.
    None,
    /// Headless owner.
    Chat,
    /// Console owner.
    Console,
    /// A transfer holds the lock until the old process is reaped and the new one starts.
    Switching {
        /// Requested settled owner.
        to: DriverMode,
    },
}

impl From<DriverMode> for LockState {
    fn from(mode: DriverMode) -> Self {
        match mode {
            DriverMode::None => Self::None,
            DriverMode::Chat => Self::Chat,
            DriverMode::Console => Self::Console,
        }
    }
}

/// Requests accepted by the lock's exhaustive transition table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// The start of every binding generation: in the chat, unless the agent runs already.
    Start,
    /// Transfer ownership.
    Switch(DriverMode),
    /// Cancel any pending transfer and release ownership.
    Stop,
}

/// A pure decision; process work and settled publications belong to the actor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transition {
    /// Already in the requested state.
    Stay,
    /// Retain the lock during an ownership transfer.
    Begin(DriverMode),
    /// Another operation owns the lock.
    Busy,
}

/// Decide every `(state, request)` pair without performing side effects.
#[must_use]
pub const fn transition(state: LockState, request: Request) -> Transition {
    use DriverMode::{Chat, Console, None};
    use Transition::{Begin, Busy, Stay};
    match (state, request) {
        (LockState::None, Request::Stop | Request::Switch(None))
        | (LockState::Chat, Request::Start | Request::Switch(Chat))
        | (LockState::Console, Request::Start | Request::Switch(Console)) => Stay,
        (_, Request::Stop) => Begin(None),
        (LockState::Switching { .. }, _) => Busy,
        (LockState::None, Request::Start) => Begin(Chat),
        (_, Request::Switch(to)) => Begin(to),
    }
}
