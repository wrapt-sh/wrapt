//! The privacy service's admin data types: requests, tasks, exports, retention rules and legal
//! holds (plan D7, D8, D12). The REST layer serializes them as they are; none holds a secret.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::time::Timestamp;

use crate::report::{EraseMode, ExportBundle};
use crate::subject::{SubjectIdentifiers, SubjectKind};

/// What a data-subject request asks for (GDPR Art. 15 to 21).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RequestType {
    /// Access: an export of everything held.
    Access,
    /// Erasure.
    Erasure,
    /// Rectification (handled by hand, recorded here).
    Rectification,
    /// Restriction of processing (handled by hand).
    Restriction,
    /// Objection (handled by hand).
    Objection,
}

impl RequestType {
    /// The stored value (`privacy.request.type`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Access => "access",
            Self::Erasure => "erasure",
            Self::Rectification => "rectification",
            Self::Restriction => "restriction",
            Self::Objection => "objection",
        }
    }

    /// Reads the stored value.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "access" => Some(Self::Access),
            "erasure" => Some(Self::Erasure),
            "rectification" => Some(Self::Rectification),
            "restriction" => Some(Self::Restriction),
            "objection" => Some(Self::Objection),
            _ => None,
        }
    }

    /// True for the types that have no fan-out: an admin records the outcome when closing.
    #[must_use]
    pub const fn is_manual(self) -> bool {
        matches!(
            self,
            Self::Rectification | Self::Restriction | Self::Objection
        )
    }
}

/// Where a request is in its life (`received -> verified -> in_progress -> completed | failed
/// -> closed`, or `received -> rejected`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RequestStatus {
    /// Logged, identity not verified yet.
    Received,
    /// Identity verified; an erasure waits for its tombstone ledger.
    Verified,
    /// Handlers are working.
    InProgress,
    /// Every handler is done (an access export is ready).
    Completed,
    /// A handler failed for good; an admin can retry.
    Failed,
    /// An admin closed the request.
    Closed,
    /// An admin rejected the request.
    Rejected,
}

impl RequestStatus {
    /// The stored value (`privacy.request.status`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Received => "received",
            Self::Verified => "verified",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Closed => "closed",
            Self::Rejected => "rejected",
        }
    }

    /// Reads the stored value.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "received" => Some(Self::Received),
            "verified" => Some(Self::Verified),
            "in_progress" => Some(Self::InProgress),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "closed" => Some(Self::Closed),
            "rejected" => Some(Self::Rejected),
            _ => None,
        }
    }

    /// True while the request still needs attention (the deadline applies).
    #[must_use]
    pub const fn is_open(self) -> bool {
        matches!(
            self,
            Self::Received | Self::Verified | Self::InProgress | Self::Failed
        )
    }
}

/// How a request reached us.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RequestSource {
    /// Logged by an admin.
    Admin,
    /// Read from the privacy mailbox.
    Mailbox,
    /// Re-applied by `restore-tombstones`.
    Restore,
}

impl RequestSource {
    /// The stored value (`privacy.request.source`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Mailbox => "mailbox",
            Self::Restore => "restore",
        }
    }

    /// Reads the stored value.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "admin" => Some(Self::Admin),
            "mailbox" => Some(Self::Mailbox),
            "restore" => Some(Self::Restore),
            _ => None,
        }
    }
}

/// The state of one handler's work on a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = PrivacyTaskStatus)]
pub enum TaskStatus {
    /// Not started (or reset for a retry).
    Pending,
    /// A job is working on it.
    Running,
    /// Waiting for a cleanup to be confirmed (file bytes).
    Waiting,
    /// Finished.
    Done,
    /// Failed for good.
    Failed,
}

impl TaskStatus {
    /// The stored value (`privacy.request_task.status`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }

    /// Reads the stored value.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "pending" => Some(Self::Pending),
            "running" => Some(Self::Running),
            "waiting" => Some(Self::Waiting),
            "done" => Some(Self::Done),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// A request to log. The identifiers are as the admin typed them (raw): the service validates
/// them before it normalizes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Intake {
    /// What is asked.
    #[serde(rename = "type")]
    pub request_type: RequestType,
    /// Staff, external person or visitor.
    pub subject_kind: SubjectKind,
    /// What identifies the subject (its own `kind` is ignored in favour of `subject_kind`).
    pub identifiers: SubjectIdentifiers,
    /// Delete or pseudonymize; required for erasure, refused for the other types.
    #[serde(default)]
    pub erase_mode: Option<EraseMode>,
    /// `admin` or `mailbox`.
    pub source: RequestSource,
    /// When the request arrived; defaults to now and may not be in the future.
    #[serde(default)]
    pub received_at: Option<Timestamp>,
    /// Free notes for the admins.
    #[serde(default)]
    pub notes: Option<String>,
}

/// A stored request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Request {
    /// The request id.
    pub id: Uuid,
    /// What is asked.
    #[serde(rename = "type")]
    pub request_type: RequestType,
    /// Delete or pseudonymize, for erasure.
    pub erase_mode: Option<EraseMode>,
    /// The subject row.
    pub subject_id: Uuid,
    /// Staff, external person or visitor.
    pub subject_kind: SubjectKind,
    /// How it arrived.
    pub source: RequestSource,
    /// Where it is.
    pub status: RequestStatus,
    /// When it arrived.
    pub received_at: Timestamp,
    /// `received_at` plus 30 days.
    pub due_at: Timestamp,
    /// Admin notes.
    pub notes: Option<String>,
    /// The outcome recorded on close or reject.
    pub outcome: Option<String>,
    /// Who logged it.
    pub created_by: Uuid,
    /// Who verified the identity.
    pub verified_by: Option<Uuid>,
    /// When.
    pub verified_at: Option<Timestamp>,
    /// When the tombstone ledger was written outside Postgres (erasure).
    pub ledger_written_at: Option<Timestamp>,
    /// When the handlers finished.
    pub completed_at: Option<Timestamp>,
    /// Who closed it.
    pub closed_by: Option<Uuid>,
    /// When.
    pub closed_at: Option<Timestamp>,
    /// When the day-20 alert fired.
    pub alerted_at: Option<Timestamp>,
    /// When the day-25 escalation fired.
    pub escalated_at: Option<Timestamp>,
    /// When the access export expires, once assembled.
    pub export_expires_at: Option<Timestamp>,
    /// The request a restore re-applied.
    pub reapply_of: Option<Uuid>,
    /// Created.
    pub created_at: Timestamp,
    /// Last changed.
    pub updated_at: Timestamp,
}

/// One handler's work on a request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TaskView {
    /// The module.
    pub module: String,
    /// 1 (source stores) or 2 (derived stores).
    pub phase: i32,
    /// Where it is.
    pub status: TaskStatus,
    /// Attempts used.
    pub attempts: i32,
    /// `before`, `erase`, `after` and `export` sections of the handler's work; counts only.
    #[schema(value_type = Object)]
    pub report: serde_json::Value,
    /// The last error, content-free.
    pub error: Option<String>,
    /// When the first attempt started.
    pub started_at: Option<Timestamp>,
    /// When it finished.
    pub finished_at: Option<Timestamp>,
}

/// A request with its subject and tasks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct RequestDetail {
    /// The request.
    pub request: Request,
    /// The verified identifiers; `None` once the erasure scrubbed them.
    pub identifiers: Option<SubjectIdentifiers>,
    /// True when the subject's identifiers were replaced by hashes.
    pub scrubbed: bool,
    /// One per handler.
    pub tasks: Vec<TaskView>,
    /// Whole days until `due_at` (negative when overdue).
    pub days_left: i64,
    /// True when an access export can be downloaded now.
    pub export_ready: bool,
}

/// What a request list can be filtered by.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestFilter {
    /// Only this status.
    pub status: Option<RequestStatus>,
    /// Only this type.
    pub request_type: Option<RequestType>,
}

/// A page of requests, newest first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct RequestPage {
    /// The requests.
    pub items: Vec<Request>,
    /// The cursor for the next page, when there is one.
    pub next: Option<Uuid>,
}

/// Rows left out of an export download because the downloading admin cannot read them. Never
/// names the rows.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, utoipa::ToSchema,
)]
pub struct Withheld {
    /// The module.
    pub module: String,
    /// The store.
    pub store: String,
    /// `acl` or `dc:<data class>`.
    pub requirement: String,
    /// How many rows.
    pub count: u64,
}

/// An access export as one admin may read it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ExportDownload {
    /// The request.
    pub request_id: Uuid,
    /// When the export was assembled.
    pub generated_at: Timestamp,
    /// The subject's kind.
    pub subject_kind: SubjectKind,
    /// Every module's bundle, without the rows that are withheld.
    #[schema(value_type = Vec<Object>)]
    pub modules: Vec<ExportBundle>,
    /// What was left out, by module, store and requirement.
    pub withheld: Vec<Withheld>,
}

/// An audited override of a sweeper rule's retention.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct OverrideView {
    /// Days to keep.
    pub days: i32,
    /// Why.
    pub reason: String,
    /// Who set it.
    pub set_by: Uuid,
    /// When.
    pub set_at: Timestamp,
}

/// A retention rule with its override.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct RuleView {
    /// The rule key.
    pub key: String,
    /// The owning module.
    pub module: String,
    /// What data it covers.
    pub data: String,
    /// The default retention, as text.
    pub default: String,
    /// Who enforces it, as text (`sweeper`, `job: ...`).
    pub enforcement: String,
    /// True when an override is accepted.
    pub overridable: bool,
    /// The override, when one is set.
    #[serde(rename = "override")]
    pub override_: Option<OverrideView>,
    /// What applies now, as text.
    pub effective: String,
}

/// A legal hold on an entity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct HoldView {
    /// The hold id.
    pub id: Uuid,
    /// The held entity.
    pub entity_id: Uuid,
    /// Its reference.
    pub entity_ref: String,
    /// Why.
    pub reason: String,
    /// Who placed it.
    pub placed_by: Uuid,
    /// When.
    pub placed_at: Timestamp,
    /// Who released it.
    pub released_by: Option<Uuid>,
    /// When.
    pub released_at: Option<Timestamp>,
    /// Why.
    pub release_reason: Option<String>,
}

/// One row of a retention sweep.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SweepView {
    /// The sweep run.
    pub run_id: Uuid,
    /// The module.
    pub module: String,
    /// `pending`, `running`, `done` or `failed`.
    pub status: String,
    /// What the handler reported.
    #[schema(value_type = Object)]
    pub report: serde_json::Value,
    /// The last error.
    pub error: Option<String>,
    /// When the sweep was planned.
    pub created_at: Timestamp,
    /// When it finished.
    pub finished_at: Option<Timestamp>,
}

/// A task of a restore's replay request that is not done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct RestoreTask {
    /// The replay request.
    pub request: Uuid,
    /// The module.
    pub module: String,
    /// The task's status (`pending`, `running`, `waiting` or `failed`).
    pub status: String,
}

/// What `restore_tombstones` did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct RestoreReport {
    /// Tombstone objects loaded into `privacy.tombstone`.
    pub tombstones_loaded: u64,
    /// Replay records applied (erasure re-run).
    pub replays_applied: u64,
    /// Replay records skipped because the database already completed that request.
    pub replays_skipped: u64,
    /// Objects or tasks that failed in this run.
    pub failed: u64,
    /// Replay requests (`source = restore`, from this or an earlier restore) that are not yet
    /// completed or closed.
    #[serde(default)]
    pub unfinished: u64,
    /// The tasks of those requests that are not done.
    #[serde(default)]
    pub unfinished_tasks: Vec<RestoreTask>,
}

impl RestoreReport {
    /// Why the restore is not complete, or `None` when every erasure is re-applied: the message
    /// the command prints before it exits non-zero.
    #[must_use]
    pub fn failure_message(&self) -> Option<String> {
        if self.failed == 0 && self.unfinished == 0 {
            return None;
        }
        let tasks = self
            .unfinished_tasks
            .iter()
            .map(|t| format!("{} {} ({})", t.request, t.module, t.status))
            .collect::<Vec<_>>()
            .join(", ");
        Some(format!(
            "{} failure(s) and {} unfinished replay request(s); remaining tasks: [{tasks}]. \
             Run the worker (pending file cleanup finishes there) and re-run \
             `privacy restore-tombstones` until it reports none before serving traffic",
            self.failed, self.unfinished
        ))
    }
}
