//! Dedicated browser console WebSocket protocol (ADR-0053 and ADR-0024).

use serde::{Deserialize, Serialize};

use crate::claims::Mode;

/// Required WebSocket subprotocol.
pub const SUBPROTOCOL: &str = "harness.console.v1";

/// Validated client control frame. Binary frames carry terminal bytes separately.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case", try_from = "WireClientFrame")]
pub enum ClientFrame {
    /// Resize this viewer's PTY (only interactive clients size the shared window).
    Resize {
        /// Columns, 1 through 1000.
        cols: u16,
        /// Rows, 1 through 1000.
        rows: u16,
    },
    /// Application-level keepalive.
    Ping,
    /// Select a tmux window for this viewer.
    Window {
        /// Nonempty name, up to 64 Unicode characters; no control characters, `:` or `.`.
        name: String,
    },
    /// Open a new shell tab and show it to this viewer (interactive viewers only; threadd names it).
    WindowOpen,
    /// Close a shell or setup tab (interactive viewers only).
    WindowClose {
        /// The same rules as [`ClientFrame::Window`]'s name.
        name: String,
    },
}

#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "snake_case", deny_unknown_fields)]
enum WireClientFrame {
    Resize { cols: u16, rows: u16 },
    Ping {},
    Window { name: String },
    WindowOpen {},
    WindowClose { name: String },
}

/// A tmux window name a browser may send: nonempty, up to 64 Unicode characters, no control
/// characters, `:` or `.`.
fn window_name(name: String) -> Result<String, FrameError> {
    if name.is_empty()
        || name.chars().count() > 64
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, ':' | '.'))
    {
        return Err(FrameError::InvalidWindow);
    }
    Ok(name)
}

/// A client frame is malformed or violates the browser protocol.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    /// Invalid JSON, unknown tag/field or wrong field type.
    #[error("invalid console frame: {0}")]
    Json(#[from] serde_json::Error),
    /// A resize is outside the permitted range.
    #[error("terminal columns and rows must be between 1 and 1000")]
    InvalidSize,
    /// A tmux window name is empty, too long or contains a forbidden character.
    #[error("invalid console window name")]
    InvalidWindow,
}

impl TryFrom<WireClientFrame> for ClientFrame {
    type Error = FrameError;

    fn try_from(frame: WireClientFrame) -> Result<Self, Self::Error> {
        match frame {
            WireClientFrame::Resize { cols, rows } => {
                if !(1..=1000).contains(&cols) || !(1..=1000).contains(&rows) {
                    return Err(FrameError::InvalidSize);
                }
                Ok(Self::Resize { cols, rows })
            }
            WireClientFrame::Ping {} => Ok(Self::Ping),
            WireClientFrame::Window { name } => Ok(Self::Window {
                name: window_name(name)?,
            }),
            WireClientFrame::WindowOpen {} => Ok(Self::WindowOpen),
            WireClientFrame::WindowClose { name } => Ok(Self::WindowClose {
                name: window_name(name)?,
            }),
        }
    }
}

impl ClientFrame {
    /// Parses a complete UTF-8 JSON frame, refusing unknown fields/tags and invalid dimensions
    /// or window names. WebSocket text decoding must reject non-UTF-8 before calling this method.
    ///
    /// # Errors
    /// Returns [`FrameError`] for any malformed or invalid frame.
    pub fn parse(text: &str) -> Result<Self, FrameError> {
        serde_json::from_str::<WireClientFrame>(text)?.try_into()
    }
}

/// Console error codes. `forbidden` and `thread_suspended` stop browser retries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The PTY session ended; retry with a fresh ticket.
    SessionEnded,
    /// Thread suspension ends retries.
    ThreadSuspended,
    /// Access revoked or thread frozen; stop retries.
    Forbidden,
    /// Gateway shutdown; retry with backoff.
    GatewayRestart,
    /// Tunnel or authorization service unavailable; retry with backoff.
    Unavailable,
}

/// A viewer displayed in a status frame, by handle rather than raw id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Viewer {
    /// User handle, such as `@mo`.
    pub user: String,
    /// Current effective access.
    pub mode: Mode,
}

/// The setup tab's state in a status frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupState {
    /// A setup run is in progress.
    Running,
    /// The last setup run failed and its window is still open.
    Failed,
}

impl SetupState {
    /// Reads threadd's `Status.setup`; anything but `running` or `failed` is no setup tab state.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "running" => Some(Self::Running),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// JSON gateway control frames; binary frames carry terminal output separately.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum GatewayFrame {
    /// Initial mode or a live access downgrade.
    Mode {
        /// Whether input must be disabled.
        #[serde(rename = "readOnly")]
        read_only: bool,
    },
    /// PTY process exit status.
    Exit {
        /// Signed process exit code.
        code: i32,
    },
    /// Why this connection is ending.
    Error {
        /// Stable browser error code.
        code: ErrorCode,
    },
    /// Reply to a client ping.
    Pong,
    /// Thread presence, windows and the latest active writer.
    Status {
        /// Current driver, `none` until AG6c supplies one.
        driver: String,
        /// Viewers with handles and effective modes.
        viewers: Vec<Viewer>,
        /// Tmux window names in index order.
        windows: Vec<String>,
        /// Handle of the interactive viewer whose input or resize most recently sized the window.
        #[serde(rename = "sizedBy", default, skip_serializing_if = "Option::is_none")]
        sized_by: Option<String>,
        /// This machine opens and closes tabs (`window_open`, `window_close`); omitted when false.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        tabs: bool,
        /// The setup tab's state; omitted when there is none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        setup: Option<SetupState>,
    },
    /// The window this viewer now shows: after its own select or new tab, or when its tab closed.
    Selected {
        /// Tmux window name.
        window: String,
    },
    /// Slow-viewer queue overflow: a fresh PTY redraw is coming.
    CatchingUp,
}
