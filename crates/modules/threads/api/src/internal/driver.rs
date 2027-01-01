//! Commands for the in-VM driver, long-polled by threadd (through the control plane or the
//! console gateway).

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    ApprovalDecision, ApprovalId, Autonomy, CommandOutcome, DriverCommandKind, DriverMode, Effort,
};

/// What the driver must do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DriverCommandBody {
    /// Send a message to the agent.
    Send {
        /// The text.
        text: String,
        /// Entity references (`T-205`) attached to the message.
        #[serde(default)]
        refs: Vec<String>,
        /// Files attached to the message (threads-composer TC6): the guest downloads each before
        /// the agent sees the message.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<SendAttachment>,
        /// Interrupt the running turn first.
        #[serde(default)]
        interrupt: bool,
        /// Run this turn in plan mode: the agent plans without changing anything and asks for
        /// approval of its plan (threads-composer TC5). Sent only to a sandbox whose guest
        /// (`plan_mode_v1`) and control plane (`relay_plan_mode_v1`) declare it; omitted when off.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        plan: bool,
    },
    /// Stop the current turn.
    Interrupt,
    /// Answer an approval request.
    Approve {
        /// The approval.
        approval_id: ApprovalId,
        /// The decision.
        decision: ApprovalDecision,
        /// An optional message to the agent.
        #[serde(default)]
        message: Option<String>,
    },
    /// Hand the session to the chat driver or the console.
    SwitchDriver {
        /// The driver that takes over.
        to: DriverMode,
        /// Interrupt the running turn instead of waiting for it.
        #[serde(default)]
        interrupt: bool,
    },
    /// Change the permission mode (`bypassPermissions`, `default` or `auto` for Claude). `auto`
    /// is sent only to a sandbox whose guest and control plane declare `model_controls_v1`.
    SetPermissionMode {
        /// The mode.
        mode: Autonomy,
    },
    /// Change the model, effort and fast mode from the next turn (ADR-0052 amendment
    /// 2026-12-04). Carries the thread's settings after the change, not a delta. Sent only to a
    /// sandbox whose guest (`model_controls_v1`) and control plane (`relay_model_controls_v1`)
    /// declare it.
    SetModel {
        /// The model id.
        model: String,
        /// The effort; absent means the model's own default (OS5b-1, `effort_default_v1`): the
        /// core sends the catalog's default effort when the agent reports one (Codex) and none
        /// otherwise. A driver without `effort_default_v1` keeps the earlier effort instead, so
        /// the core refuses to return a Claude thread on such a machine to `null`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<Effort>,
        /// Fast mode.
        #[serde(default)]
        fast: bool,
    },
    /// Restart the driver with the same session (new seat, new tools).
    RestartDriver {
        /// A short machine reason such as `seat_rotated` or `sources_changed`.
        #[serde(default)]
        reason: String,
    },
    /// Remove the seat credential from the VM (memory and tmpfs). Its acknowledgement is the
    /// barrier before the seat can be leased again.
    ScrubCredentials,
    /// Fetch the credentials again now; sent only to a sandbox whose guest and control plane
    /// declare it. Not a barrier: it releases no lease and scrubs nothing.
    RefreshCredentials,
    /// Stop the driver. Acknowledged like a scrub: after it the VM holds no seat.
    Stop,
}

/// A file attached to a `send` command (threads-composer TC6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendAttachment {
    /// The file name as the person uploaded it.
    pub name: String,
    /// The files-service id the guest downloads.
    pub file_id: Uuid,
}

impl DriverCommandBody {
    /// The kind, for storage in `threads.driver_command.kind`.
    #[must_use]
    pub const fn kind(&self) -> DriverCommandKind {
        match self {
            Self::Send { .. } => DriverCommandKind::Send,
            Self::Interrupt => DriverCommandKind::Interrupt,
            Self::Approve { .. } => DriverCommandKind::Approve,
            Self::SwitchDriver { .. } => DriverCommandKind::SwitchDriver,
            Self::SetPermissionMode { .. } => DriverCommandKind::SetPermissionMode,
            Self::SetModel { .. } => DriverCommandKind::SetModel,
            Self::RestartDriver { .. } => DriverCommandKind::RestartDriver,
            Self::ScrubCredentials => DriverCommandKind::ScrubCredentials,
            Self::RefreshCredentials => DriverCommandKind::RefreshCredentials,
            Self::Stop => DriverCommandKind::Stop,
        }
    }
}

/// A driver command with its position. `seq` is dense per thread; a command is delivered again
/// until it is acknowledged, so the driver must treat a repeated `seq` as already handled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverCommand {
    /// Sequence number, 1-based.
    pub seq: u64,
    /// The sandbox generation the command was issued for.
    pub generation: u64,
    /// What to do.
    #[serde(flatten)]
    pub body: DriverCommandBody,
}

/// Query of `GET /sandbox/{id}/driver-commands`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverCommandsQuery {
    /// The sandbox generation; commands of other generations are not returned.
    pub generation: u64,
    /// The highest `seq` already handled; only later commands are returned.
    #[serde(default)]
    pub after: u64,
    /// Long-poll wait, `20s` at most.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<String>,
}

/// The answer of `GET /sandbox/{id}/driver-commands` (an empty list after the wait, or `204`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverCommandsResponse {
    /// Unacknowledged commands in `seq` order.
    pub commands: Vec<DriverCommand>,
}

/// The `detail` of a `failed` acknowledgement with which a driver refuses a command of another
/// generation than its own: it did nothing with it.
pub const ACK_STALE_GENERATION: &str = "stale generation";

/// `POST /sandbox/{id}/driver-commands/{seq}:ack`: the driver's acknowledgement. Idempotent;
/// answers `204`. The ack of `scrub_credentials` or `stop` is the barrier that frees the seat
/// lease; a stale generation answers `409 stale_generation` and changes nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverCommandAck {
    /// The sandbox generation.
    pub generation: u64,
    /// How it went.
    pub outcome: CommandOutcome,
    /// A short note, such as why it failed. No content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}
