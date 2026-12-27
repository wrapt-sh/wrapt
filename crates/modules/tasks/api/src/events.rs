//! Version-one payloads (ADR-0006). Description text and keys of unrelated tasks never occur
//! in task snapshots or field changes. Events naming two tasks carry their conjunction ACL.
//!
//! New fields added to a published version must be optional or `#[serde(default)]`, so stored
//! events and older producers continue to decode during a rolling deploy.

use std::collections::BTreeMap;

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer, ser::SerializeMap};
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::{Actor, Date};

use crate::{CancelReason, OriginChannel, Priority, RelationKind, TaskStatus, TaskVisibility};

/// Wire-compatible with the platform's `AclSnapshot`, without depending on its implementation
/// crate. Relation and parent emitters compute `AclSnapshot::conjunction` before converting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventAcl {
    /// Organisation or restricted visibility.
    pub visibility: TaskVisibility,
    /// Principals in the computed snapshot, at most 100.
    #[schemars(length(max = 100))]
    #[schemars(with = "Vec<String>")]
    pub principals: Vec<Uuid>,
    /// Data class, if any.
    #[serde(default)]
    pub data_class: Option<String>,
}

/// Bounded snapshot shared by creation events. No description, parent, duplicate hints,
/// provider metadata or AI provenance is copied into the event log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskSnapshotV1 {
    /// Number in the subject key.
    pub number: i64,
    /// Title, at most 255 Unicode characters.
    #[schemars(length(min = 1, max = 255))]
    pub title: String,
    /// Type key.
    #[serde(rename = "type")]
    pub type_key: String,
    /// Workflow status.
    pub status: TaskStatus,
    /// Priority.
    pub priority: Priority,
    /// Single assignee, if any.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub assignee_id: Option<Uuid>,
    /// Label ids; display names are not repeated in event diffs.
    #[serde(default)]
    #[schemars(length(max = 50))]
    #[schemars(with = "Vec<String>")]
    pub labels: Vec<Uuid>,
    /// Due calendar date.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub due_date: Option<Date>,
    /// Deprecated since PJ8d: the old Threads project was removed from tasks. Always null; the
    /// field stays because removing it from v1 needs a v2 and an upcaster (ADR-0006).
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub project_id: Option<Uuid>,
    /// Fractional rank.
    pub rank: String,
    /// Description revision instead of the content.
    pub description_rev: i64,
    /// UTF-8 byte length of the stored description (at most 102400).
    #[schemars(range(min = 0, max = 102400))]
    pub description_bytes: u32,
    /// Custom values, bounded to 16 KiB as stored JSON by the write path and database.
    pub custom: BTreeMap<String, Value>,
    /// Creation channel.
    pub origin_channel: OriginChannel,
    /// At most 500 characters, and absent for restricted sources.
    #[serde(default)]
    #[schemars(length(max = 500))]
    pub source_excerpt: Option<String>,
}

/// Payload of `tasks.task.created`: the new task's bounded snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskCreatedV1 {
    /// Snapshot fields, flattened on the wire.
    #[serde(flatten)]
    pub snapshot: TaskSnapshotV1,
}

/// Payload of `tasks.task.suggested`: a snapshot plus suggestion routing information.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskSuggestedV1 {
    /// Snapshot fields, flattened on the wire.
    #[serde(flatten)]
    pub snapshot: TaskSnapshotV1,
    /// The C1 producer identity; the same actor shape as the event envelope.
    #[schemars(with = "Value")]
    pub suggested_by: Actor,
    /// Suggested recipient; this does not assign the task.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub assignee_hint: Option<Uuid>,
    /// Fallback recipient and escalation owner.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub owner_hint: Option<Uuid>,
    /// Producer confidence.
    #[serde(default)]
    pub confidence: Option<f64>,
}

/// One changed field. For `description`, these values are revision numbers and the wire
/// spelling is `{from_rev, to_rev}`. Other fields serialize as `{from, to}`. Parent changes and
/// duplicate targets have their own conjunction-ACL events and never appear here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FieldChange {
    /// Old value (or description revision).
    pub from: Value,
    /// New value (or description revision).
    pub to: Value,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct DescriptionRevisionChange {
    #[schemars(range(min = 0))]
    from_rev: i64,
    #[schemars(range(min = 0))]
    to_rev: i64,
}

// Parent and duplicate references require a conjunction-ACL event; a whole suggestion document
// contains duplicate references. Description content must never enter the permanent event log.
const FORBIDDEN_CHANGE_FIELDS: &[&str] = &[
    "description_md",
    "parent",
    "parent_id",
    "merged_into",
    "duplicates",
    "suggestion",
];

fn serialize_changes<S>(
    changes: &BTreeMap<String, FieldChange>,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    let mut map = serializer.serialize_map(Some(changes.len()))?;
    for (field, change) in changes {
        if FORBIDDEN_CHANGE_FIELDS.contains(&field.as_str()) {
            return Err(serde::ser::Error::custom(
                "this field cannot occur in a task update event",
            ));
        }
        if field == "description" {
            let from_rev =
                serde_json::from_value(change.from.clone()).map_err(serde::ser::Error::custom)?;
            let to_rev =
                serde_json::from_value(change.to.clone()).map_err(serde::ser::Error::custom)?;
            map.serialize_entry(field, &DescriptionRevisionChange { from_rev, to_rev })?;
        } else {
            map.serialize_entry(field, change)?;
        }
    }
    map.end()
}

fn deserialize_changes<'de, D>(d: D) -> Result<BTreeMap<String, FieldChange>, D::Error>
where
    D: Deserializer<'de>,
{
    let map = BTreeMap::<String, Value>::deserialize(d)?;
    map.into_iter()
        .map(|(field, value)| {
            if FORBIDDEN_CHANGE_FIELDS.contains(&field.as_str()) {
                return Err(serde::de::Error::custom(
                    "this field cannot occur in a task update event",
                ));
            }
            let change = if field == "description" {
                let revision: DescriptionRevisionChange =
                    serde_json::from_value(value).map_err(serde::de::Error::custom)?;
                FieldChange {
                    from: Value::from(revision.from_rev),
                    to: Value::from(revision.to_rev),
                }
            } else {
                serde_json::from_value(value).map_err(serde::de::Error::custom)?
            };
            Ok((field, change))
        })
        .collect()
}

fn changes_schema(generator: &mut SchemaGenerator) -> Schema {
    let field = generator.subschema_for::<FieldChange>();
    let description = generator.subschema_for::<DescriptionRevisionChange>();
    schemars::json_schema!({
        "type": "object",
        "properties": {"description": description},
        "propertyNames": {"not": {"enum": FORBIDDEN_CHANGE_FIELDS}},
        "additionalProperties": field
    })
}

/// Payload of `tasks.task.updated`: changed fields only, without description content or parent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskUpdatedV1 {
    /// Field diffs. Custom changes total at most 16 KiB per side; labels are ids and principals
    /// are bounded by count. A description change carries revisions only. Description content,
    /// parent/merge targets and whole suggestion documents are refused on both encode and decode.
    #[serde(
        serialize_with = "serialize_changes",
        deserialize_with = "deserialize_changes"
    )]
    #[schemars(schema_with = "changes_schema")]
    pub changes: BTreeMap<String, FieldChange>,
    /// Why automation moved the task, when it did (WK3, ADR-0035). Optional inside v1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<StatusCause>,
}

/// Payload of `tasks.task.status_changed`, emitted alongside the single activity update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskStatusChangedV1 {
    /// Previous status.
    pub from: TaskStatus,
    /// Current status.
    pub to: TaskStatus,
    /// Why automation moved the task, when it did (WK3, ADR-0035). Optional inside v1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<StatusCause>,
}

/// Why a status change happened without a person choosing it: the GitHub rule that fired
/// (ADR-0035 Decision 5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StatusCause {
    /// The source of the cause; `github`.
    pub kind: String,
    /// The rule: `started`, `in_review` or `done`.
    pub rule: String,
    /// What happened: `branch_created`, `opened`, `ready_for_review`, `review_requested`,
    /// `merged`, `linked` or `reconciled`.
    pub event: String,
    /// `owner/name`.
    pub repo_full_name: String,
    /// Pull-request number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<i64>,
    /// Branch name, for a branch cause.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Web URL of the pull request or branch.
    pub url: String,
    /// The GitHub login of whoever caused it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_login: Option<String>,
    /// The Wrapt user that login is mapped to (`tasks.github.people`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub by_user_id: Option<Uuid>,
    /// The mapped Wrapt handle (`@maya`), resolved when the event is written so the activity
    /// summary can name the person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_handle: Option<String>,
    /// `X-GitHub-Delivery` of the webhook, for webhook causes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_id: Option<String>,
}

/// A code link as the events carry it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodeLinkSnapshot {
    /// Link id.
    #[schemars(with = "String")]
    pub id: Uuid,
    /// `pr` or `branch`.
    pub kind: String,
    /// Provider; `github`.
    pub provider: String,
    /// `owner/name`.
    pub repo_full_name: String,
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
    /// `active`, `deleted`, `draft`, `open`, `merged` or `closed`.
    pub state: String,
    /// Whether merging completes the task.
    pub closing: bool,
    /// `branch_name`, `title`, `body`, `api` or `thread`.
    pub source: String,
    /// The author's GitHub login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_login: Option<String>,
}

/// Payload of `tasks.code_link.added`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodeLinkAddedV1 {
    /// The new link.
    pub link: CodeLinkSnapshot,
    /// `X-GitHub-Delivery`, for webhook causes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_id: Option<String>,
    /// GitHub login of whoever caused it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_login: Option<String>,
}

/// Payload of `tasks.code_link.state_changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodeLinkStateChangedV1 {
    /// Link id.
    #[schemars(with = "String")]
    pub link_id: Uuid,
    /// `pr` or `branch`.
    pub kind: String,
    /// `owner/name`.
    pub repo_full_name: String,
    /// Pull-request number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<i64>,
    /// Branch name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Web URL.
    pub url: String,
    /// Title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// State before.
    pub from: String,
    /// State after.
    pub to: String,
    /// The branch a pull request merges into.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    /// `X-GitHub-Delivery`, for webhook causes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_id: Option<String>,
    /// GitHub login of whoever caused it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_login: Option<String>,
    /// True when this closed-unmerged pull request raises the R4 notice (ADR-0035 Decision 5).
    #[serde(default)]
    pub closed_unmerged_notice: bool,
}

/// Why a code link was removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CodeLinkRemoval {
    /// The key left the title and body.
    KeyRemoved,
    /// A person or agent unlinked it.
    Unlinked,
}

/// Payload of `tasks.code_link.removed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodeLinkRemovedV1 {
    /// Link id.
    #[schemars(with = "String")]
    pub link_id: Uuid,
    /// `pr` or `branch`.
    pub kind: String,
    /// `owner/name`.
    pub repo_full_name: String,
    /// Pull-request number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<i64>,
    /// Branch name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Web URL.
    pub url: String,
    /// Why.
    pub reason: CodeLinkRemoval,
}

/// Visible metadata that changed on a link without a state change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodeLinkChanges {
    /// New title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// New closing flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closing: Option<bool>,
    /// New source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// New base branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    /// New author login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_login: Option<String>,
}

/// Payload of `tasks.code_link.updated` (no activity entry; open drawers refresh).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodeLinkUpdatedV1 {
    /// Link id.
    #[schemars(with = "String")]
    pub link_id: Uuid,
    /// What changed.
    pub changes: CodeLinkChanges,
}

/// Why the R4 notice of a task ended through a link change (plan D8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttentionClearedReason {
    /// The flagged pull request was reopened.
    Reopened,
    /// Another closing pull request of the task is open or draft.
    OpenPr,
    /// The flagged link was removed (unlinked, or its key left the title and body).
    Unlinked,
    /// The flagged link no longer closes the task.
    NotClosing,
}

/// Payload of `tasks.code_link.attention_cleared` (no activity entry): the task-level
/// predicate behind `tasks.pr_closed_unmerged` turned false through a link change, so the
/// Inbox item resolves. Status changes resolve through `tasks.task.status_changed` instead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodeLinkAttentionClearedV1 {
    /// The link whose flag was cleared.
    #[schemars(with = "String")]
    pub link_id: Uuid,
    /// What changed.
    pub reason: AttentionClearedReason,
}

/// Payload of `tasks.task.assigned`, also used when privacy narrowing clears an assignee.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskAssignedV1 {
    /// Previous assignee.
    #[schemars(with = "Option<String>")]
    pub from: Option<Uuid>,
    /// Current assignee.
    #[schemars(with = "Option<String>")]
    pub to: Option<Uuid>,
}

/// Payload of `tasks.task.suggestion_accepted`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SuggestionAcceptedV1 {
    /// Accepted status (`todo` or `backlog`).
    pub status: TaskStatus,
    /// Assignee after acceptance.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub assignee_id: Option<Uuid>,
}

/// Payload of `tasks.task.suggestion_dismissed`; deliberately carries no merge target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SuggestionDismissedV1 {
    /// Dismissal or C1 withdrawal reason.
    pub reason: CancelReason,
}

/// Payload of `tasks.task.suggestion_rerouted`; resolves old Inbox items before raising new ones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SuggestionReroutedV1 {
    /// Current workflow status. Older events lack it and describe suggestion routing.
    #[serde(default)]
    pub status: Option<TaskStatus>,
    /// Previous recipient (assignee hint, else owner hint).
    #[schemars(with = "Option<String>")]
    pub previous: Option<Uuid>,
    /// Current recipient, or none when privacy narrowing removed the last hint.
    #[schemars(with = "Option<String>")]
    pub current: Option<Uuid>,
}

/// Payload of `tasks.task.visibility_changed`; the new ACL is also the envelope's ACL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VisibilityChangedV1 {
    /// New task ACL.
    pub acl: EventAcl,
}

/// Payload of `tasks.task.archived`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskArchivedV1 {}
/// Payload of `tasks.task.unarchived`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskUnarchivedV1 {}
/// Payload of `tasks.task.deleted` (soft deletion).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskDeletedV1 {}

/// Payload of `tasks.task.restored`; restoring a dismissed suggestion reopens its Inbox item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskRestoredV1 {
    /// Restored workflow status.
    pub status: TaskStatus,
    /// Suggested recipient, if restoring a suggestion.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub assignee_hint: Option<Uuid>,
    /// Fallback suggestion recipient.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub owner_hint: Option<Uuid>,
}

/// Payload of `tasks.task.suggestion_reminder_due`, committed with the reminder marker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SuggestionReminderDueV1 {
    /// Reminder recipient; no item is raised if no eligible recipient remains.
    #[schemars(with = "Option<String>")]
    pub recipient: Option<Uuid>,
}
/// Payload of `tasks.task.suggestion_escalation_due`, committed with the escalation marker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SuggestionEscalationDueV1 {
    /// Source owner or another eligible escalation recipient.
    #[schemars(with = "Option<String>")]
    pub recipient: Option<Uuid>,
}
/// Payload of `tasks.task.due_soon`, committed with its per-date marker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DueSoonV1 {
    /// Assignee whose local date was used.
    #[schemars(with = "String")]
    pub assignee_id: Uuid,
    /// Due date that triggered this notice.
    #[schemars(with = "String")]
    pub due_date: Date,
}
/// Payload of `tasks.task.overdue`, committed with its per-date marker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OverdueV1 {
    /// Assignee whose local date was used.
    #[schemars(with = "String")]
    pub assignee_id: Uuid,
    /// Due date that triggered this notice.
    #[schemars(with = "String")]
    pub due_date: Date,
}
/// Payload of `tasks.task.due_cleared`; unrelated edits never emit it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DueClearedV1 {
    /// Previous assignee whose alert is resolved.
    #[schemars(with = "Option<String>")]
    pub assignee_id: Option<Uuid>,
    /// Date whose due condition ended.
    #[schemars(with = "Option<String>")]
    pub due_date: Option<Date>,
}

/// Payload of `tasks.relation.added`; payload, facets and envelope use the conjunction ACL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RelationAddedV1 {
    /// Relation id.
    #[schemars(with = "String")]
    pub id: Uuid,
    /// Relation kind.
    pub kind: RelationKind,
    /// Target task id, also used for its activity timeline.
    #[schemars(with = "String")]
    pub target_id: Uuid,
    /// Target key. The subject names the source.
    pub target: String,
    /// Conjunction of both endpoint ACLs.
    pub acl: EventAcl,
}
/// Payload of `tasks.relation.removed`; retains the former endpoint's conjunction ACL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RelationRemovedV1 {
    /// Relation id.
    #[schemars(with = "String")]
    pub id: Uuid,
    /// Relation kind.
    pub kind: RelationKind,
    /// Former target task id.
    #[schemars(with = "String")]
    pub target_id: Uuid,
    /// Former target key.
    pub target: String,
    /// Conjunction of both endpoint ACLs.
    pub acl: EventAcl,
}
/// Payload of `tasks.task.parent_changed`; never represented in the ordinary update event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ParentChangedV1 {
    /// Previous parent key, if there was one.
    pub previous: Option<String>,
    /// Current parent key, if there is one.
    pub current: Option<String>,
    /// Previous parent id, for its activity timeline.
    #[schemars(with = "Option<String>")]
    pub previous_id: Option<Uuid>,
    /// Current parent id, for its activity timeline.
    #[schemars(with = "Option<String>")]
    pub current_id: Option<Uuid>,
    /// Conjunction of the child and every parent named in this event.
    pub acl: EventAcl,
}
