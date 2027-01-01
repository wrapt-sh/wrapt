//! Normalized event schema v1 (ADR-0052 section 7), exactly as the ADR gives it:
//!
//! ```json
//! { "v": 1, "thread": "TH-1", "seq": 1042, "at": "2026-10-20T13:06:11.204Z",
//!   "turn": "tu_01JB", "origin": "chat", "kind": "tool.completed",
//!   "data": { "call_id": "c_17", "status": "ok", "summary": "ok · 13 passed",
//!             "exit_code": 0, "output_ref": "blob:0190a1b2-0000-7000-8000-000000000001" } }
//! ```
//!
//! The driver emits the envelope without `thread` and `seq` (see
//! [`crate::internal::NewEvent`]); the core assigns `seq` (the offset of
//! `channel:thread:TH-n/output`) and stores the event in `threads.event`.
//!
//! **Forward compatibility.** `kind` is an open string in storage. [`EventKind`] knows the kinds
//! below and keeps any other value as [`EventKind::Unknown`]; [`Event::data`] is the raw JSON and
//! round-trips byte for byte, and [`EventData::decode`] never fails for an unknown kind. Typed
//! `data` structs accept (and ignore) fields added later; fields added to a published struct are
//! optional.

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::Timestamp;

use crate::{ApprovalDecision, ApprovalKind, EventOrigin};

/// The schema version this module describes.
pub const VERSION: u8 = 1;

/// Payload fields larger than this many bytes are stored as blobs and replaced by a
/// `"blob:<id>"` reference (`output_ref`, `diff_ref`).
pub const MAX_INLINE_BYTES: usize = 64 * 1024;

macro_rules! kinds {
    ($($(#[$m:meta])* $variant:ident => $wire:literal),+ $(,)?) => {
        /// The `kind` of an event. Known kinds are listed below; any other string is kept as
        /// [`EventKind::Unknown`] and replayed verbatim.
        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        pub enum EventKind {
            $($(#[$m])* $variant,)+
            /// A kind this version of the schema does not know, kept as received.
            Unknown(String),
        }
        impl EventKind {
            /// Every known kind in table order.
            pub const KNOWN: &'static [EventKind] = &[$(EventKind::$variant),+];
            /// The wire string.
            #[must_use]
            pub fn as_str(&self) -> &str {
                match self { $(Self::$variant => $wire,)+ Self::Unknown(s) => s }
            }
            /// Parses a wire string; unknown strings become [`EventKind::Unknown`].
            #[must_use]
            pub fn from_wire(s: &str) -> Self {
                match s { $($wire => Self::$variant,)+ other => Self::Unknown(other.to_owned()) }
            }
        }
    };
}

kinds! {
    /// A turn began.
    TurnStarted => "turn.started",
    /// A turn ended (done, interrupted or failed).
    TurnCompleted => "turn.completed",
    /// A person's message.
    MessageUser => "message.user",
    /// A partial agent message. Not persisted.
    MessageAgentDelta => "message.agent.delta",
    /// A complete agent message.
    MessageAgent => "message.agent",
    /// Reasoning summary, if the agent provides one.
    Reasoning => "reasoning",
    /// A tool call began.
    ToolStarted => "tool.started",
    /// A tool call ended.
    ToolCompleted => "tool.completed",
    /// A chunk of tool output. Not persisted.
    ToolOutputDelta => "tool.output.delta",
    /// A file was changed.
    FileChanged => "file.changed",
    /// The agent's plan changed.
    PlanUpdated => "plan.updated",
    /// The agent asks for approval.
    ApprovalRequested => "approval.requested",
    /// An approval was decided.
    ApprovalResolved => "approval.resolved",
    /// Token usage of a turn.
    Usage => "usage",
    /// A note from the Wrapt (mode switch, resume, warning, error card).
    System => "system",
    /// The git status of the thread's repositories (TC8). Not persisted: the core keeps
    /// only the latest report in `threads.thread.git` and gives the event no `seq`.
    GitStatus => "git.status",
    /// The size of the agent's current context after a turn (TC10). Not persisted: the core
    /// keeps only the latest in `threads.thread` and gives the event no `seq`.
    ContextReport => "context.report",
}

impl EventKind {
    /// Whether the kind is a delta: published on `channel:thread:TH-n/delta`, never stored and
    /// never given a `seq`.
    #[must_use]
    pub fn is_delta(&self) -> bool {
        matches!(self, Self::MessageAgentDelta | Self::ToolOutputDelta)
    }

    /// Whether events of this kind are stored in `threads.event` and replayable. Deltas,
    /// `git.status` and `context.report` (state reports, not history) are not.
    #[must_use]
    pub fn is_persisted(&self) -> bool {
        !self.is_delta() && !matches!(self, Self::GitStatus | Self::ContextReport)
    }
}

impl fmt::Display for EventKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for EventKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for EventKind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        Ok(Self::from_wire(&text))
    }
}

impl JsonSchema for EventKind {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "EventKindV1".into()
    }
    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({ "type": "string", "minLength": 1, "maxLength": 100 })
    }
}

/// One normalized event as stored and streamed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Schema version, always 1 here.
    pub v: u8,
    /// The thread key, `TH-1`.
    pub thread: String,
    /// Dense per-thread sequence number; the offset of `channel:thread:TH-n/output`.
    pub seq: u64,
    /// When the event happened (UTC, millisecond precision on the wire).
    pub at: Timestamp,
    /// The turn the event belongs to, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<String>,
    /// The tool-use id of the subagent that produced the event (ADR-0052, TC7); absent for the
    /// main agent's events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Where the event came from.
    pub origin: EventOrigin,
    /// What kind of event it is.
    pub kind: EventKind,
    /// The kind's payload, kept as received; decode with [`Event::data`].
    pub data: Value,
}

impl Event {
    /// Decodes `data` for the event's kind. Unknown kinds decode to [`EventData::Unknown`].
    ///
    /// # Errors
    /// The payload does not match the typed struct of a known kind.
    pub fn data(&self) -> Result<EventData, serde_json::Error> {
        EventData::decode(&self.kind, &self.data)
    }
}

/// How a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TurnStatus {
    /// The agent finished.
    Done,
    /// A person stopped it.
    Interrupted,
    /// It failed; `error` says why.
    Failed,
}

/// The family of a tool call, for the chat renderer's icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolFamily {
    /// A shell command.
    Shell,
    /// A file edit or write.
    Edit,
    /// A file read.
    Read,
    /// A code or file search.
    Search,
    /// An MCP tool.
    Mcp,
    /// A web fetch or search.
    Web,
    /// A subagent.
    Subagent,
    /// Anything else.
    Other,
}

/// How a tool call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    /// It succeeded.
    Ok,
    /// It failed.
    Error,
    /// A person or a rule refused it.
    Denied,
}

/// What happened to a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileChange {
    /// New file.
    Created,
    /// Edited.
    Modified,
    /// Removed.
    Deleted,
    /// Moved.
    Renamed,
}

/// State of one plan item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    /// Not started.
    Pending,
    /// In progress.
    InProgress,
    /// Finished.
    Completed,
}

/// An attachment on a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Attachment {
    /// File name.
    pub name: String,
    /// The files-service id, when uploaded through the Wrapt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub file_id: Option<Uuid>,
}

/// `turn.started`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TurnStartedData {
    /// The person whose message started the turn, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub by: Option<Uuid>,
}

/// `turn.completed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TurnCompletedData {
    /// How the turn ended.
    pub status: TurnStatus,
    /// Why it failed, for `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `message.user`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessageUserData {
    /// The message text.
    pub text: String,
    /// Attached files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
    /// The sender.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub by: Option<Uuid>,
    /// The person asked for a plan first (threads-composer TC5): the turn runs in the agent's
    /// plan mode. Omitted when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub plan: bool,
    /// The `seq` of the message this one repeats: it may not have reached the agent
    /// (`message.undelivered`), and a person sent it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resend_of: Option<u64>,
}

/// `message.agent.delta` (not persisted).
///
/// `text` is incremental: only the text added since the previous delta of `msg_id`. When the
/// `thread/delta` stream coalesces under its rate limit, the server concatenates consecutive
/// deltas of the same `msg_id` (in order), so one frame can carry several chunks; deltas of
/// different messages are never mixed. A subscriber that joins late may receive a fragment
/// (the last coalesced value) and must rely on the persisted `message.agent` event, which
/// carries the full text, for the whole message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessageAgentDeltaData {
    /// The message the chunk belongs to.
    pub msg_id: String,
    /// The text added.
    pub text: String,
}

/// `message.agent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessageAgentData {
    /// The message id (matches earlier deltas).
    pub msg_id: String,
    /// The full text.
    pub text: String,
}

/// `reasoning`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReasoningData {
    /// The summary, when the agent provides one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// `tool.started`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ToolStartedData {
    /// Identifies the call across `tool.started` and `tool.completed`.
    pub call_id: String,
    /// The tool family.
    pub family: ToolFamily,
    /// The tool name.
    pub name: String,
    /// The MCP server, for `mcp`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// The Wrapt module the MCP tool belongs to (`meetings` for `meetings.search`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    /// The call input, bounded by the driver.
    #[serde(default)]
    pub input: Value,
}

/// `tool.completed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ToolCompletedData {
    /// Identifies the call.
    pub call_id: String,
    /// How it ended.
    pub status: ToolStatus,
    /// One-line summary for the card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Exit code, for shell calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    /// Reference to the full output (`blob:<id>`), when it exceeded the inline limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_ref: Option<String>,
    /// The output itself, when small.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// The tool family, repeated for renderers that only see the completion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<ToolFamily>,
    /// The tool name, repeated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// `tool.output.delta` (not persisted).
///
/// `chunk` is incremental: only the output added since the previous delta of `call_id`. When
/// the `thread/delta` stream coalesces, the server concatenates consecutive deltas of the same
/// `call_id` (in order); deltas of different calls are never mixed. A late subscriber may
/// receive a fragment and must rely on the persisted `tool.completed` event for the final output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ToolOutputDeltaData {
    /// The call the chunk belongs to.
    pub call_id: String,
    /// The output added.
    pub chunk: String,
}

/// `file.changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FileChangedData {
    /// Path relative to the workspace.
    pub path: String,
    /// What happened.
    pub change: FileChange,
    /// Lines added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additions: Option<u64>,
    /// Lines removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletions: Option<u64>,
    /// Reference to the diff (`blob:<id>`), when large.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_ref: Option<String>,
    /// The diff itself, when small.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
}

/// One item of the agent's plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PlanItem {
    /// What the step is.
    pub text: String,
    /// Where it stands.
    pub status: PlanStatus,
}

/// `plan.updated`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PlanUpdatedData {
    /// The whole plan.
    pub items: Vec<PlanItem>,
}

/// `approval.requested`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ApprovalRequestedData {
    /// The approval's id (`threads.approval.id`).
    #[schemars(with = "String")]
    pub approval_id: Uuid,
    /// The tool call waiting, for `tool` approvals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    /// Tool permission, a question or a plan.
    pub kind: ApprovalKind,
    /// What is asked: the tool and input, or the question text.
    #[serde(default)]
    pub details: Value,
}

/// `approval.resolved`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ApprovalResolvedData {
    /// The approval's id.
    #[schemars(with = "String")]
    pub approval_id: Uuid,
    /// The decision.
    pub decision: ApprovalDecision,
    /// Who decided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub by: Option<Uuid>,
    /// An optional message to the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// `usage`: token counts of a turn for one model. There is no cost estimate: Wrapt has
/// no budgets or metering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UsageData {
    /// The model id.
    pub model: String,
    /// Input tokens.
    #[serde(default)]
    pub input: u64,
    /// Cache-read tokens.
    #[serde(default)]
    pub cache_read: u64,
    /// Cache-write tokens.
    #[serde(default)]
    pub cache_write: u64,
    /// Output tokens.
    #[serde(default)]
    pub output: u64,
}

/// `git.status`: the git state of the thread's repositories, as threadd last read it (TC8). The
/// core keeps the latest one only (`Thread.git`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitStatusData {
    /// One entry per repository of the workspace, at most 50.
    pub repos: Vec<crate::GitRepoStatus>,
}

/// `context.report`: how full the agent's context is after a turn (TC10). The guest sends at most
/// one per turn. The core keeps the latest one only (`Thread.context_usage`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ContextReportData {
    /// Tokens of the agent's last main-loop request: input, cache-read and cache-write.
    pub used: u64,
    /// The model's context window in tokens, when the agent knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<u64>,
}

/// `system`: a note from the Wrapt, e.g. `setup.failed`, `driver.switched`, `resumed`.
///
/// Members beside `code` and `text` (stored in `data` as sent; the typed form keeps the two):
///
/// * `driver.switched {to}`: `to` is the driver now in charge (`chat` or `console`);
/// * `resumed {seconds, image?}`: the Wrapt posts it when a resumed thread reaches `ready`;
/// * `capacity.waiting {resumes_at}`: the Wrapt posts it when the thread starts waiting for
///   capacity; `resumes_at` is a timestamp and the text carries the UTC `HH:MM`;
/// * `message.undelivered {message}`: the container stopped while the `message.user` with that
///   `seq` was on its way, so it may not have reached the agent. A person can send it again;
/// * `session.started {session_id}`: the Codex driver reports the session it created. From the
///   live generation it sets the thread's agent session id when that is still empty (never
///   overwritten); a `session_id` that is not a UUID is ignored and the event is still stored.
///   Later bindings (`GET /sandbox/{id}/binding`) carry it as `session_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SystemData {
    /// A stable machine code.
    pub code: String,
    /// The text shown in the chat.
    pub text: String,
}

/// The typed form of an event's `data`.
#[derive(Debug, Clone, PartialEq)]
pub enum EventData {
    /// `turn.started`.
    TurnStarted(TurnStartedData),
    /// `turn.completed`.
    TurnCompleted(TurnCompletedData),
    /// `message.user`.
    MessageUser(MessageUserData),
    /// `message.agent.delta`.
    MessageAgentDelta(MessageAgentDeltaData),
    /// `message.agent`.
    MessageAgent(MessageAgentData),
    /// `reasoning`.
    Reasoning(ReasoningData),
    /// `tool.started`.
    ToolStarted(ToolStartedData),
    /// `tool.completed`.
    ToolCompleted(ToolCompletedData),
    /// `tool.output.delta`.
    ToolOutputDelta(ToolOutputDeltaData),
    /// `file.changed`.
    FileChanged(FileChangedData),
    /// `plan.updated`.
    PlanUpdated(PlanUpdatedData),
    /// `approval.requested`.
    ApprovalRequested(ApprovalRequestedData),
    /// `approval.resolved`.
    ApprovalResolved(ApprovalResolvedData),
    /// `usage`.
    Usage(UsageData),
    /// `system`.
    System(SystemData),
    /// `git.status`.
    GitStatus(GitStatusData),
    /// `context.report`.
    ContextReport(ContextReportData),
    /// A kind this version does not know; the raw payload is preserved.
    Unknown {
        /// The kind as received.
        kind: String,
        /// The payload as received.
        data: Value,
    },
}

impl EventData {
    /// Decodes `data` as the typed struct of `kind`.
    ///
    /// # Errors
    /// The payload does not match a known kind's struct. Unknown kinds never fail.
    pub fn decode(kind: &EventKind, data: &Value) -> Result<Self, serde_json::Error> {
        fn de<T: serde::de::DeserializeOwned>(data: &Value) -> Result<T, serde_json::Error> {
            T::deserialize(data)
        }
        Ok(match kind {
            EventKind::TurnStarted => Self::TurnStarted(de(data)?),
            EventKind::TurnCompleted => Self::TurnCompleted(de(data)?),
            EventKind::MessageUser => Self::MessageUser(de(data)?),
            EventKind::MessageAgentDelta => Self::MessageAgentDelta(de(data)?),
            EventKind::MessageAgent => Self::MessageAgent(de(data)?),
            EventKind::Reasoning => Self::Reasoning(de(data)?),
            EventKind::ToolStarted => Self::ToolStarted(de(data)?),
            EventKind::ToolCompleted => Self::ToolCompleted(de(data)?),
            EventKind::ToolOutputDelta => Self::ToolOutputDelta(de(data)?),
            EventKind::FileChanged => Self::FileChanged(de(data)?),
            EventKind::PlanUpdated => Self::PlanUpdated(de(data)?),
            EventKind::ApprovalRequested => Self::ApprovalRequested(de(data)?),
            EventKind::ApprovalResolved => Self::ApprovalResolved(de(data)?),
            EventKind::Usage => Self::Usage(de(data)?),
            EventKind::System => Self::System(de(data)?),
            EventKind::GitStatus => Self::GitStatus(de(data)?),
            EventKind::ContextReport => Self::ContextReport(de(data)?),
            EventKind::Unknown(k) => Self::Unknown {
                kind: k.clone(),
                data: data.clone(),
            },
        })
    }
}
