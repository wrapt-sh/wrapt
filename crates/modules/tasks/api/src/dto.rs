//! Reader DTOs and commands. Input objects refuse unknown members (ADR-0004).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::query::QueryRequest;
use wrapt_core::{Actor, Date, Problem, Timestamp, Version};

use crate::{
    CancelReason, CompletedWindow, LabelId, Mode, OriginChannel, Priority, RelationId,
    RelationKind, StatusCategory, TaskId, TaskStatus, TaskVisibility,
};

/// Who changed an entity and through which actor (ADR-0004).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Attribution {
    /// The accountable person or system user.
    pub user_id: UserId,
    /// The actor that performed the write.
    pub via: Actor,
}

/// Visible provenance of a task, with excerpts removed when source privacy requires it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Source {
    /// The source reference.
    #[serde(rename = "ref")]
    #[schema(rename = "ref")]
    pub reference: String,
    /// ADR-0008 anchor, separate from provider metadata.
    pub anchor: Option<String>,
    /// Producer-specific metadata.
    pub meta: Option<Value>,
    /// At most 500 characters; absent for restricted sources.
    pub excerpt: Option<String>,
}

/// Source supplied to C1; authorization and ACL inheritance happen in the service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceInput {
    /// The source reference; unknown and unreadable sources give the same validation error.
    #[serde(rename = "ref")]
    #[schema(rename = "ref")]
    pub reference: String,
    /// ADR-0008 anchor.
    #[serde(default)]
    pub anchor: Option<String>,
    /// Producer-specific metadata.
    #[serde(default)]
    pub meta: Option<Value>,
    /// At most 500 characters; discarded for a restricted source.
    #[serde(default)]
    pub excerpt: Option<String>,
    /// Source owner, used as a suggestion routing fallback.
    #[serde(default)]
    pub owner: Option<UserId>,
}

/// A duplicate hint that has passed the current viewer's visibility check.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DuplicateHint {
    /// The candidate task's id.
    pub id: TaskId,
    /// The candidate's key.
    pub key: String,
    /// Its current title, disclosed only while readable.
    pub title: String,
    /// Current trigram title similarity; candidates retain their creation-time order.
    pub similarity: f64,
}

/// Suggestion state presented to a reader; duplicates are filtered on every read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SuggestionInfo {
    /// Stored document version (currently 1).
    pub v: u8,
    /// Producer identity used by C1's producer guard.
    pub suggested_by: Actor,
    /// Suggested recipient, without assigning the task.
    pub assignee_hint: Option<UserId>,
    /// Fallback recipient and escalation owner.
    pub owner_hint: Option<UserId>,
    /// Producer confidence, when supplied.
    pub confidence: Option<f64>,
    /// Up to three visible duplicate hints.
    pub duplicates: Vec<DuplicateHint>,
    /// A person's edit disables the producer's normal patch and withdrawal rights.
    pub edited_by_person: bool,
    /// Reminder marker, written atomically with its event.
    pub reminded_at: Option<Timestamp>,
    /// Escalation marker, written atomically with its event.
    pub escalated_at: Option<Timestamp>,
}

/// Counts of live sub-tasks readable by the current viewer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ChildCounts {
    /// All readable children.
    pub total: u32,
    /// Readable children in `done`.
    pub done: u32,
}

/// A ready attachment listed for the task's current viewer by the files service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TaskAttachment {
    /// The file id.
    pub id: Uuid,
    /// The sanitised file name.
    pub filename: String,
    /// The sniffed content type.
    pub content_type: String,
    /// The size in bytes.
    pub size_bytes: u64,
    /// When the upload was registered.
    pub created_at: Timestamp,
    /// The accountable user.
    pub created_by: Uuid,
    /// The uploader's display name from identity; null when unknown.
    pub created_by_name: Option<String>,
    /// The agent's subject ref when an agent acted.
    pub agent_ref: Option<String>,
    /// Download path, `/api/v1/files/{id}/content`, redirecting to the bytes.
    pub content_url: String,
}

/// A task with ADR-0004 entity fields and viewer-scoped derived values.
///
/// Responses carrying this DTO must use `varies_with_access`; its version is for write
/// preconditions, because attachments, parent, children, blockers, subscriptions and duplicates can change
/// independently of this row's version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Task {
    /// The UUIDv7 id.
    pub id: TaskId,
    /// The human key, `T-n`.
    pub key: String,
    /// Canonical reference, equal to the key.
    #[serde(rename = "ref")]
    #[schema(rename = "ref")]
    pub reference: String,
    /// Number in the key.
    pub number: i64,
    /// Optimistic-concurrency version.
    pub version: Version,
    /// Creation instant.
    pub created_at: Timestamp,
    /// Last row change.
    pub updated_at: Timestamp,
    /// Creation attribution.
    pub created_by: Attribution,
    /// Last change attribution.
    pub updated_by: Attribution,
    /// Archive instant, if archived.
    pub archived_at: Option<Timestamp>,
    /// Trash instant, available on authorized trash and restore responses.
    pub deleted_at: Option<Timestamp>,
    /// Canonical application path, `/tasks/T-n`.
    pub url: String,
    /// Task type key.
    #[serde(rename = "type")]
    #[schema(rename = "type")]
    pub type_key: String,
    /// Title, 1 to 255 characters.
    pub title: String,
    /// Stored Markdown, at most 100 KiB in UTF-8 bytes.
    pub description_md: String,
    /// Current description revision.
    pub description_rev: i64,
    /// Workflow status.
    pub status: TaskStatus,
    /// Category derived from status.
    pub status_category: StatusCategory,
    /// Priority string.
    pub priority: Priority,
    /// The single assignee, if any.
    pub assignee_id: Option<UserId>,
    /// Fractional order within the status column.
    pub rank: String,
    /// Due calendar date.
    pub due_date: Option<Date>,
    /// The workspace project the task belongs to (ADR-0112); absent for a task with none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectRef>,
    /// First entry to started work, never cleared.
    pub started_at: Option<Timestamp>,
    /// Entry to `done`, cleared when leaving it.
    pub completed_at: Option<Timestamp>,
    /// Entry to `canceled`, cleared when leaving it.
    pub canceled_at: Option<Timestamp>,
    /// Present exactly when canceled.
    pub cancel_reason: Option<CancelReason>,
    /// Values validated against this type's field set; at most 16 KiB as stored JSON.
    pub custom: Map<String, Value>,
    /// ADR-0009 visibility.
    pub visibility: TaskVisibility,
    /// ACL principal ids.
    pub principals: Vec<Uuid>,
    /// Entity-level data class inherited from the source, if any.
    pub data_class: Option<String>,
    /// Derived creation channel.
    pub origin_channel: OriginChannel,
    /// Producer-supplied AI provenance.
    pub ai_provenance: Option<Value>,
    /// Producer-namespace C1 idempotency key, if supplied.
    pub idempotency_key: Option<String>,
    /// Labels with display properties.
    pub labels: Vec<LabelRef>,
    /// Ready files, oldest first; null when not loaded or the files service is unavailable.
    #[schema(required = true)]
    pub attachments: Option<Vec<TaskAttachment>>,
    /// Counts of readable children only.
    pub children: ChildCounts,
    /// An open, readable task blocks this one.
    pub blocked: bool,
    /// The current viewer is subscribed.
    pub subscribed: bool,
    /// Parent key, only when the parent is readable.
    pub parent: Option<String>,
    /// Visible source provenance.
    pub source: Option<Source>,
    /// Suggestion state, retained after acceptance or dismissal.
    pub suggestion: Option<SuggestionInfo>,
}

/// The keys of the viewer's favourite tasks that the viewer can still read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TaskFavourites {
    /// Task keys, most recently favourited first.
    pub keys: Vec<String>,
}

/// Largest `limit` of [`ChangedSince`].
pub const CHANGED_SINCE_MAX: u32 = 200;

/// Input of `TasksService::changed_since`: tasks changed at or after `since`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ChangedSince {
    /// Inclusive lower bound on `updated_at`.
    pub since: Timestamp,
    /// Most rows to return, 1 to 200.
    pub limit: u32,
}

/// One changed task as `changed_since` reports it: no description, labels or relations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TaskChange {
    /// The human key, `T-n`.
    pub key: String,
    /// Title, as the caller may read it.
    pub title: String,
    /// Workflow status.
    pub status: TaskStatus,
    /// Category derived from status.
    pub status_category: StatusCategory,
    /// ADR-0009 visibility.
    pub visibility: TaskVisibility,
    /// Entity-level data class, if any.
    pub data_class: Option<String>,
    /// The single assignee, if any.
    pub assignee_id: Option<UserId>,
    /// Creation instant.
    pub created_at: Timestamp,
    /// Last row change.
    pub updated_at: Timestamp,
    /// Entry to `done`, cleared when leaving it.
    pub completed_at: Option<Timestamp>,
}

/// ADR-0031 list row; references and counts include only readable tasks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TaskSummary {
    /// Task id.
    pub id: TaskId,
    /// Human key.
    pub key: String,
    /// Title.
    pub title: String,
    /// Status.
    pub status: TaskStatus,
    /// Priority.
    pub priority: Priority,
    /// ADR-0009 visibility.
    pub visibility: TaskVisibility,
    /// Assignee.
    pub assignee_id: Option<UserId>,
    /// The workspace project the task belongs to (ADR-0112); absent for a task with none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectRef>,
    /// Type key.
    #[serde(rename = "type")]
    #[schema(rename = "type")]
    pub type_key: String,
    /// Labels.
    pub labels: Vec<LabelRef>,
    /// Due calendar date.
    pub due_date: Option<Date>,
    /// Readable parent key.
    pub parent: Option<String>,
    /// Manual order.
    pub rank: String,
    /// Readable child counts.
    pub children: ChildCounts,
    /// Whether a readable open blocker exists.
    pub blocked: bool,
    /// Last change.
    pub updated_at: Timestamp,
    /// Version for write preconditions.
    pub version: Version,
}

fn default_task_type() -> String {
    "dev".to_owned()
}

/// C1 create/suggest command, also the public `POST /tasks` body.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateTask {
    /// Defaults to `suggest` for agents and `create` for people and trusted producers.
    #[serde(default)]
    pub mode: Option<Mode>,
    /// Title, 1 to 255 characters after trimming.
    #[schema(min_length = 1, max_length = 255)]
    pub title: String,
    /// One of the seeded type keys; defaults to `dev`.
    #[serde(rename = "type", default = "default_task_type")]
    #[schema(rename = "type", default = "dev")]
    pub type_key: String,
    /// Initial status, constrained by mode.
    #[serde(default)]
    pub status: Option<TaskStatus>,
    /// Required when creating a canceled task; regular task reasons only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_reason: Option<CancelReason>,
    /// No priority when absent.
    #[serde(default)]
    pub priority: Option<Priority>,
    /// Assignee, who must be able to read the resulting task.
    #[serde(default)]
    pub assignee_id: Option<UserId>,
    /// Label names; unknown names are created. At most 50.
    #[serde(default)]
    #[schema(max_items = 50)]
    pub labels: Vec<String>,
    /// Due date.
    #[serde(default)]
    pub due_date: Option<Date>,
    /// A readable top-level parent's key.
    #[serde(default)]
    pub parent: Option<String>,
    /// Absent (or null) uses the type template; an explicit empty string stays blank. At most
    /// 100 KiB in bytes.
    #[serde(default)]
    pub description_md: Option<String>,
    /// The workspace project, by slug or id (ADR-0112). Absent: the parent's project, else the
    /// caller's only project (the Default project while isolation is off), else
    /// `422 project.required`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Custom field values, at most 16 KiB as stored JSON.
    #[serde(default)]
    pub custom: Map<String, Value>,
    /// Defaults to org, subject to source inheritance.
    #[serde(default)]
    pub visibility: Option<TaskVisibility>,
    /// ACL principal ids; at most 100 before adding required guest/caller principals.
    #[serde(default)]
    #[schema(max_items = 100)]
    pub principals: Vec<Uuid>,
    /// Source authorized and linked in the creating transaction.
    #[serde(default)]
    pub source: Option<SourceInput>,
    /// Suggestion recipient, without assigning the task.
    #[serde(default)]
    pub assignee_hint: Option<UserId>,
    /// Producer confidence.
    #[serde(default)]
    pub confidence: Option<f64>,
    /// AI provenance.
    #[serde(default)]
    pub ai_provenance: Option<Value>,
    /// Producer-namespace deduplication key (separate from HTTP `Idempotency-Key`).
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// The workspace project of a task: what a screen needs to name it (ADR-0112).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = TaskProjectRef)]
pub struct ProjectRef {
    /// The project id.
    pub id: Uuid,
    /// The URL slug.
    pub slug: String,
    /// The display name.
    pub name: String,
}

/// People's merge patch: absence keeps a value, null clears nullable fields. Custom values
/// merge by key and a null custom value removes that key. Descriptions use `EditDescription`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskPatch {
    /// A new title.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub title: Option<String>,
    /// A new type; fields no longer mapped are removed.
    #[serde(
        default,
        rename = "type",
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    #[schema(rename = "type")]
    pub type_key: Option<String>,
    /// A regular workflow status; cannot enter or leave `suggested`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub status: Option<TaskStatus>,
    /// Cancellation reason, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub cancel_reason: Option<Option<CancelReason>>,
    /// Priority, using `none` to clear it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub priority: Option<Priority>,
    /// Assignee, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub assignee_id: Option<Option<UserId>>,
    /// Complete replacement label names; an empty array removes all labels.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    #[schema(max_items = 50)]
    pub labels: Option<Vec<String>>,
    /// Due date, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub due_date: Option<Option<Date>>,
    /// Parent key, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub parent: Option<Option<String>>,
    /// Per-key custom merge patch.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub custom: Option<Map<String, Value>>,
}

/// C1 producer-only provenance patch; the source reference cannot change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SourcePatch {
    /// Source anchor, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub anchor: Option<Option<String>>,
    /// Producer metadata, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub meta: Option<Option<Value>>,
    /// Excerpt, clearable and refused for a restricted source.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub excerpt: Option<Option<String>>,
}

/// C1 producer patch, accepted only while no other person has edited the suggestion.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SuggestionPatch {
    /// New title.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub title: Option<String>,
    /// Whole Markdown replacement; increments the description revision and keeps history.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub description_md: Option<String>,
    /// Due date, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub due_date: Option<Option<Date>>,
    /// Priority.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub priority: Option<Priority>,
    /// Per-key custom merge patch.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub custom: Option<Map<String, Value>>,
    /// Recipient hint, clearable; never assigns the task.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub assignee_hint: Option<Option<UserId>>,
    /// Fallback owner hint, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::nullable"
    )]
    pub owner_hint: Option<Option<UserId>>,
    /// Provenance members only, without changing the source ref.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::patch::present"
    )]
    pub source: Option<SourcePatch>,
}

/// Reorders a task using anchors' current neighbours under the target column lock.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MoveTask {
    /// Target column, or the current one when absent.
    pub status: Option<TaskStatus>,
    /// Key of an anchor to place the task after.
    pub after: Option<String>,
    /// Key of an anchor to place the task before.
    pub before: Option<String>,
}

/// Accepts a suggestion into regular work.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AcceptSuggestion {
    /// `todo` by default; only `todo` and `backlog` are accepted.
    pub status: Option<TaskStatus>,
    /// Optional assignee.
    pub assignee_id: Option<UserId>,
    /// Optional readable top-level parent.
    pub parent: Option<String>,
}

/// Dismisses a suggestion; `superseded` is the C1 producer withdrawal path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DismissSuggestion {
    /// `dismissed`, `superseded`, `stale` or `duplicate`, subject to actor rules.
    pub reason: CancelReason,
    /// Optional readable target for a duplicate merge; never carried by dismissal events.
    #[serde(default)]
    pub merged_into: Option<String>,
}

/// People's sharing command and C1 producer privacy narrowing command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetVisibility {
    /// Requested visibility.
    pub visibility: TaskVisibility,
    /// Requested principal ids; the producer path never adds its caller.
    #[schema(max_items = 100)]
    pub principals: Vec<Uuid>,
    /// Entity-level data class to set (C1 producers only, for example `recordings.private`).
    /// A producer may set a class on a task without one or repeat the same class; changing a
    /// class is refused and an absent value leaves the class as it is. The task's graph entity
    /// ACL carries the class in the same transaction.
    #[serde(default)]
    pub data_class: Option<String>,
}

/// Saves a description against a known revision, merging concurrent changes when possible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EditDescription {
    /// Revision whose Markdown the editor started from.
    pub base_rev: i64,
    /// Full replacement Markdown, at most 100 KiB in UTF-8 bytes.
    pub markdown: String,
}

/// Flattened extension members of a `412` description merge conflict's RFC 9457 problem.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DescriptionConflict {
    /// Current task, authorized from the locked row.
    pub current: Task,
    /// Current stored Markdown.
    pub theirs: String,
    /// The caller's proposed Markdown.
    pub mine: String,
    /// Three-way merge output with conflict markers; absent if the base has expired or is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_with_markers: Option<String>,
}

/// Adds a relation from this task to a readable target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewRelation {
    /// Relation kind.
    pub kind: RelationKind,
    /// Target task key.
    pub target: String,
}

/// A visible relation; disclosure requires both endpoints to be readable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Relation {
    /// Relation id.
    pub id: RelationId,
    /// Kind.
    pub kind: RelationKind,
    /// Source task key.
    pub from: String,
    /// Target task key.
    pub to: String,
    /// Creation instant.
    pub created_at: Timestamp,
    /// Accountable creator.
    pub created_by: UserId,
}

/// What kind of code a link points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CodeLinkKind {
    /// A pull request.
    Pr,
    /// A branch with no pull request of its own.
    Branch,
}

/// The state of a linked pull request or branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CodeLinkState {
    /// A branch that exists.
    Active,
    /// A branch that was deleted.
    Deleted,
    /// An open draft pull request.
    Draft,
    /// An open pull request.
    Open,
    /// A merged pull request.
    Merged,
    /// A pull request closed without merge.
    Closed,
}

/// Where a link came from (ADR-0035 Decision 3 and 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CodeLinkSource {
    /// The key is in the branch name.
    BranchName,
    /// The key is in the pull request title.
    Title,
    /// The key is in the pull request body.
    Body,
    /// A person or agent linked it by URL.
    Api,
    /// A Threads session linked it.
    Thread,
}

/// Who may ask for a manual link: a person or agent through the API, or Threads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LinkOrigin {
    /// A person or agent through REST, MCP or the CLI.
    Api,
    /// A Threads session through `threads.pr.linked`.
    Thread,
}

/// The repository of a code link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CodeLinkRepository {
    /// GitHub's numeric repository id.
    pub id: i64,
    /// `owner/name`.
    pub full_name: String,
}

/// A Wrapt user a GitHub login is mapped to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CodeLinkUser {
    /// The user.
    pub id: UserId,
    /// Display name; never a raw id.
    pub name: String,
}

/// The author of a pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CodeLinkAuthor {
    /// The GitHub login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
    /// The Wrapt user the login is mapped to (setting `tasks.github.people`), if any.
    #[serde(default)]
    pub user: Option<CodeLinkUser>,
}

/// A pull request or branch linked to a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CodeLink {
    /// Link id.
    pub id: Uuid,
    /// Pull request or branch.
    pub kind: CodeLinkKind,
    /// Provider; `github`.
    pub provider: String,
    /// The repository.
    pub repository: CodeLinkRepository,
    /// Pull-request number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<i64>,
    /// Branch name (the head branch for a pull request).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Web URL.
    pub url: String,
    /// Pull-request title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Current state.
    pub state: CodeLinkState,
    /// Whether merging completes the task.
    pub closing: bool,
    /// Where the link came from.
    pub source: CodeLinkSource,
    /// The pull request's author.
    pub author: CodeLinkAuthor,
    /// The branch the pull request merges into.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    /// When the pull request was merged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<Timestamp>,
    /// When the link was created.
    pub created_at: Timestamp,
    /// When the link last changed.
    pub updated_at: Timestamp,
}

/// Links a pull request to a task (service call; REST parses a URL into it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkPullRequest {
    /// `owner/name`.
    pub repository: String,
    /// The pull request number.
    pub number: u64,
    /// Whether merging completes the task; defaults to true.
    pub closing: Option<bool>,
    /// Who is asking.
    pub source: LinkOrigin,
}

/// A label embedded in a task or list row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LabelRef {
    /// Label id.
    pub id: LabelId,
    /// Case-insensitively unique name.
    pub name: String,
    /// Display color.
    pub color: String,
}

/// A label in the label catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Label {
    /// Label id.
    pub id: LabelId,
    /// Case-insensitively unique name.
    pub name: String,
    /// Display color.
    pub color: String,
    /// Creation instant.
    pub created_at: Timestamp,
    /// Accountable creator.
    pub created_by: UserId,
    /// Archive instant.
    pub archived_at: Option<Timestamp>,
}

/// A type's field definition, including its type-specific mapping rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct FieldDefDto {
    /// Definition id.
    pub id: Uuid,
    /// Owning entity type (`task`).
    pub entity_type: String,
    /// Key in `custom`.
    pub key: String,
    /// Display label.
    pub label: String,
    /// ADR-0003 field type understood by `wrapt_core::fields`.
    #[serde(rename = "type")]
    #[schema(rename = "type")]
    pub field_type: String,
    /// Options parsed by `FieldDef::parse`.
    pub options: Value,
    /// Whether a visible value is required.
    pub required: bool,
    /// Position within this task type.
    pub position: i64,
    /// Additional type-specific validation rule.
    pub rule: Value,
    /// Archived definitions retain stored values.
    pub archived_at: Option<Timestamp>,
}

/// Seeded task type and the definitions applicable to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TaskType {
    /// Stable type key.
    pub key: String,
    /// Display label.
    pub label: String,
    /// Display color.
    pub color: String,
    /// Icon name.
    pub icon: String,
    /// Markdown inserted into an empty description.
    pub template_md: String,
    /// Catalog order.
    pub position: i64,
    /// Archive instant.
    pub archived_at: Option<Timestamp>,
    /// Field definitions in type-specific order.
    pub fields: Vec<FieldDefDto>,
    /// The workspace project this type belongs to (ADR-0112): each project has its own types, so
    /// the same key can appear once per project in a `project=all` list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectRef>,
}

/// One item of a batch, with an independent concurrency precondition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BatchUpdateItem {
    /// Task key.
    pub key: String,
    /// People's merge patch.
    pub patch: TaskPatch,
    /// Version as an alternative to a per-request `If-Match`.
    #[serde(default)]
    pub if_match: Option<Version>,
}

fn atomic_default() -> bool {
    true
}

/// Updates at most 200 tasks; agents are limited to 20, with one correlation id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BatchUpdate {
    /// Ordered items.
    #[schema(max_items = 200)]
    pub items: Vec<BatchUpdateItem>,
    /// Roll back all items on failure (the default), or report independent outcomes.
    #[serde(default = "atomic_default")]
    pub atomic: bool,
}

/// One ordered batch outcome, containing either the committed version or a problem.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct BatchUpdateResult {
    /// Requested task key.
    pub key: String,
    /// HTTP-equivalent status for this item.
    pub status: u16,
    /// Committed version on success; omitted for failed or rolled-back items.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<Version>,
    /// ADR-0004 problem on failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<Problem>,
}

/// C2 origin validation result, sufficient to prefill a future experiment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct OriginTask {
    /// Task id.
    pub id: TaskId,
    /// Task key.
    pub key: String,
    /// Type key.
    pub type_key: String,
    /// Title, disclosed only after origin authorization.
    pub title: String,
    /// Current version.
    pub version: Version,
}

/// A built-in view uses the same split as a shell saved view: plain query plus layout/options.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct BuiltInView {
    /// Stable view id, such as `all_open`.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Plain ADR-0004 query, with no Tasks-specific members.
    pub query: QueryRequest,
    /// Layout plus Tasks options, also suitable for the shell saved-view store.
    pub layout: TaskViewLayout,
}

/// Tasks options stored in a view's layout rather than its plain query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskViewLayout {
    /// `board` or `list`.
    pub view: String,
    /// Window for closed tasks unless an explicit filter overrides it.
    #[serde(default)]
    pub completed_window: CompletedWindow,
    /// Include suggestions in addition to the explicit filter.
    #[serde(default)]
    pub include_suggested: bool,
    /// Built-in view whose filter is ANDed with the saved query.
    #[serde(default)]
    pub base_view: Option<String>,
    /// Visible property names.
    #[serde(default)]
    pub properties: Vec<String>,
}

/// The access a source module copies onto the tasks that point at it (`set_source_acl`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceAcl {
    /// `org` restores organisation visibility, `restricted` limits the task to `principals`.
    pub visibility: TaskVisibility,
    /// The principals of a restricted source; empty for `org`.
    #[schema(max_items = 100)]
    pub principals: Vec<Uuid>,
}

/// What `cancel_by_source` did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CancelBySource {
    /// Tasks moved to canceled by this call.
    pub canceled: u32,
    /// Open tasks of the source that are still open (a failed one is retried by the caller).
    pub open: u32,
}
