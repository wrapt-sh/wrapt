//! Version-one event payloads (ADR-0006). Payloads carry refs, keys, enums and timestamps and
//! never run content (summaries, results, error messages, log lines).
//!
//! New fields added to a published version must be optional or `#[serde(default)]`, so stored
//! events and older producers continue to decode during a rolling deploy.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{ErrorClass, LoopClass, PauseCause, RunMode, RunStatus, TriggerKind};

/// One changed field of a loop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FieldChange {
    /// The old value.
    #[serde(default)]
    pub from: Option<String>,
    /// The new value.
    #[serde(default)]
    pub to: Option<String>,
}

/// Payload of `loops.loop.created` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoopCreatedV1 {
    /// The number in the key.
    pub number: i64,
    /// The name.
    #[schemars(length(min = 1, max = 200))]
    pub name: String,
    /// The owner's user id.
    #[schemars(with = "String")]
    pub owner_id: uuid::Uuid,
    /// The class of the first version.
    pub class: LoopClass,
    /// The template, `id@rev`.
    #[serde(default)]
    pub template: Option<String>,
    /// The linked task.
    #[serde(default)]
    pub task_ref: Option<String>,
}

/// Payload of `loops.loop.updated` (version 1): the changed fields (`name`, `owner`, `task`,
/// `draft_version`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoopUpdatedV1 {
    /// The changed fields with old and new values.
    pub changes: BTreeMap<String, FieldChange>,
}

/// Payload of `loops.loop.version_published` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoopVersionPublishedV1 {
    /// The version number now current.
    pub version: u32,
    /// The class.
    pub class: LoopClass,
    /// The template, `id@rev`.
    #[serde(default)]
    pub template: Option<String>,
    /// The version it replaced.
    #[serde(default)]
    pub previous_version: Option<u32>,
    /// Whether this publish activated the loop.
    pub activated: bool,
}

// Frozen: a published version never gains a branch (ADR-0006), so the `moving` cause arrived
// with `LoopPausedV2`. The doc comments stay as they were so the v1 schema is unchanged.
/// Why a loop is paused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "PauseCause")]
pub enum PauseCauseV1 {
    /// A person paused it.
    #[serde(rename = "manual")]
    Manual,
    /// Three consecutive failed runs (LOOP-FR-62).
    #[serde(rename = "auto_failures")]
    AutoFailures,
    /// The owner lost a declared permission (LOOP-FR-05).
    #[serde(rename = "permission_revoked")]
    PermissionRevoked,
    /// *Freeze loops* (LOOP-FR-63).
    #[serde(rename = "frozen")]
    Frozen,
}

/// Payload of `loops.loop.paused` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoopPausedV1 {
    /// Why it was paused.
    pub cause: PauseCauseV1,
    /// The reason text (at most 500 characters).
    #[serde(default)]
    #[schemars(length(max = 500))]
    pub reason: Option<String>,
    /// Whether the current run is cancelled with the pause.
    #[serde(default)]
    pub cancel_running: bool,
    /// The loop owner's user id: an Inbox recipient (an id, not content).
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub owner_id: Option<uuid::Uuid>,
    /// The published version's alert recipients: further Inbox recipients.
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub alert_recipients: Vec<uuid::Uuid>,
}

/// Payload of `loops.loop.paused`, version 2: the cause may be `moving` (OV4f, ADR-0125). The
/// upcast from version 1 changes nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoopPausedV2 {
    /// Why it was paused.
    pub cause: PauseCause,
    /// The reason text (at most 500 characters).
    #[serde(default)]
    #[schemars(length(max = 500))]
    pub reason: Option<String>,
    /// Whether the current run is cancelled with the pause.
    #[serde(default)]
    pub cancel_running: bool,
    /// The loop owner's user id: an Inbox recipient (an id, not content).
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub owner_id: Option<uuid::Uuid>,
    /// The published version's alert recipients: further Inbox recipients.
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub alert_recipients: Vec<uuid::Uuid>,
}

/// Payload of `loops.loop.resumed` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoopResumedV1 {
    /// The cause of the pause that ended.
    #[serde(default)]
    pub previous_cause: Option<PauseCauseV1>,
}

/// Payload of `loops.loop.resumed`, version 2: the cause may be `moving` (OV4f, ADR-0125). The
/// upcast from version 1 changes nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoopResumedV2 {
    /// The cause of the pause that ended.
    #[serde(default)]
    pub previous_cause: Option<PauseCause>,
}

/// Payload of `loops.loop.archived` (version 1): empty.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoopArchivedV1 {}

/// What started a run, as version 1 of the run events knew it. Frozen: a published version never
/// gains a branch (ADR-0006), so the `event` trigger arrived with [`RunEventV2`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "TriggerKind")]
pub enum TriggerKindV1 {
    /// A cron schedule.
    #[serde(rename = "cron")]
    Cron,
    /// A person or an agent.
    #[serde(rename = "manual")]
    Manual,
}

/// Payload of every `loops.run.*` event (version 1, frozen: it predates the `event` trigger). The subject of the event is the run's
/// child ref (`L-3/run-42`); there is no content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunEventV1 {
    /// The run's reference, `L-3/run-42`.
    pub run_ref: String,
    /// The loop's key, `L-3`.
    pub loop_key: String,
    /// The loop's id, so the run's activity also lands on the loop's timeline.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub loop_id: Option<uuid::Uuid>,
    /// The run number.
    pub run_number: i64,
    /// `normal` or `test`.
    pub mode: RunMode,
    /// The run's status after the event.
    pub status: RunStatus,
    /// What started the run.
    pub trigger_kind: TriggerKindV1,
    /// The error class, for failed and timed-out runs.
    #[serde(default)]
    pub error_class: Option<ErrorClass>,
    /// When the run was queued (RFC 3339).
    #[serde(default)]
    pub queued_at: Option<String>,
    /// When it started.
    #[serde(default)]
    pub started_at: Option<String>,
    /// When it finished.
    #[serde(default)]
    pub finished_at: Option<String>,
    /// The loop owner's user id: an Inbox recipient (an id, not content).
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub owner_id: Option<uuid::Uuid>,
    /// The run's version's alert recipients: further Inbox recipients.
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub alert_recipients: Vec<uuid::Uuid>,
}

/// Payload of every `loops.run.*` event (version 2: `trigger_kind` may be `event`; the upcast from version 1 changes nothing). The subject of the event is the run's
/// child ref (`L-3/run-42`); there is no content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunEventV2 {
    /// The run's reference, `L-3/run-42`.
    pub run_ref: String,
    /// The loop's key, `L-3`.
    pub loop_key: String,
    /// The loop's id, so the run's activity also lands on the loop's timeline.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub loop_id: Option<uuid::Uuid>,
    /// The run number.
    pub run_number: i64,
    /// `normal` or `test`.
    pub mode: RunMode,
    /// The run's status after the event.
    pub status: RunStatus,
    /// What started the run.
    pub trigger_kind: TriggerKind,
    /// The error class, for failed and timed-out runs.
    #[serde(default)]
    pub error_class: Option<ErrorClass>,
    /// When the run was queued (RFC 3339).
    #[serde(default)]
    pub queued_at: Option<String>,
    /// When it started.
    #[serde(default)]
    pub started_at: Option<String>,
    /// When it finished.
    #[serde(default)]
    pub finished_at: Option<String>,
    /// The loop owner's user id: an Inbox recipient (an id, not content).
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub owner_id: Option<uuid::Uuid>,
    /// The run's version's alert recipients: further Inbox recipients.
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub alert_recipients: Vec<uuid::Uuid>,
}

/// Payload of `loops.run.queued`.
pub type RunQueuedV1 = RunEventV1;
/// Payload of the same event, version 2.
pub type RunQueuedV2 = RunEventV2;
/// Payload of `loops.run.started`.
pub type RunStartedV1 = RunEventV1;
/// Payload of the same event, version 2.
pub type RunStartedV2 = RunEventV2;
/// Payload of `loops.run.skipped`.
pub type RunSkippedV1 = RunEventV1;
/// Payload of the same event, version 2.
pub type RunSkippedV2 = RunEventV2;
/// Payload of `loops.run.succeeded` (also for test runs, with `mode: test`).
pub type RunSucceededV1 = RunEventV1;
/// Payload of the same event, version 2.
pub type RunSucceededV2 = RunEventV2;
/// Payload of `loops.run.needs_review`.
pub type RunNeedsReviewV1 = RunEventV1;
/// Payload of the same event, version 2.
pub type RunNeedsReviewV2 = RunEventV2;
/// Payload of `loops.run.failed` (`status` is `failed` or `timed_out`).
pub type RunFailedV1 = RunEventV1;
/// Payload of the same event, version 2.
pub type RunFailedV2 = RunEventV2;
/// Payload of `loops.run.cancelled`.
pub type RunCancelledV1 = RunEventV1;
/// Payload of the same event, version 2.
pub type RunCancelledV2 = RunEventV2;
