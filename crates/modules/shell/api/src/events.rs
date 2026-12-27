//! Event types and payloads of the shell (ADR-0090 "Events"; ADR-0006). Payloads carry ids and
//! names, never bodies or titles.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use wrapt_core::id::UserId;
use wrapt_core::time::Timestamp;

use crate::comments::CommentId;
use crate::inbox::InboxItemId;
use crate::names::{InboxClass, Severity};
use crate::{ProposalClass, ProposalId, ProposalState, RejectReason};
use uuid::Uuid;
use wrapt_core::refs::HumanKey;

/// A proposal was submitted.
pub const PROPOSAL_SUBMITTED: &str = "review.proposal.submitted";
/// A reviewer approved a proposal.
pub const PROPOSAL_APPROVED: &str = "review.proposal.approved";
/// An approved proposal applied.
pub const PROPOSAL_APPLIED: &str = "review.proposal.applied";
/// An application certainly failed.
pub const PROPOSAL_FAILED: &str = "review.proposal.failed";
/// A reviewer rejected a proposal.
pub const PROPOSAL_REJECTED: &str = "review.proposal.rejected";
/// A pending proposal expired.
pub const PROPOSAL_EXPIRED: &str = "review.proposal.expired";
/// A proposer withdrew a proposal, or superseded it.
pub const PROPOSAL_WITHDRAWN: &str = "review.proposal.withdrawn";
/// Policy application committed.
pub const PROPOSAL_AUTO_APPLIED: &str = "review.proposal.auto_applied";
/// A proposal's effect was undone.
pub const PROPOSAL_REVERTED: &str = "review.proposal.reverted";

/// Payload of every `review.proposal.*` event (version 1, D12). The subject and ACL are the
/// target's; notes, values and messages never appear here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProposalEventV1 {
    /// Proposal id.
    #[schemars(with = "String")]
    pub id: ProposalId,
    /// Human key.
    #[schemars(with = "String")]
    pub key: HumanKey,
    /// Registered kind.
    pub kind: String,
    /// Rendering class.
    pub class: ProposalClass,
    /// Resulting state.
    pub state: ProposalState,
    /// Derived source identity.
    pub source_ref: String,
    /// Resolved source entity for related activity.
    #[schemars(with = "Option<String>")]
    pub source_id: Option<Uuid>,
    /// Accountable user.
    #[schemars(with = "String")]
    pub created_by: UserId,
    /// Reviewers and notice recipients.
    #[schemars(with = "Vec<String>")]
    pub reviewers: Vec<UserId>,
    /// `user`, `policy` or null.
    pub decided_by: Option<String>,
    /// Closed rejection reason, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<RejectReason>,
}

/// An Inbox item was created.
pub const INBOX_ITEM_CREATED: &str = "inbox.item.created";
/// An Inbox item was marked done.
pub const INBOX_ITEM_DONE: &str = "inbox.item.done";
/// An Inbox item was snoozed.
pub const INBOX_ITEM_SNOOZED: &str = "inbox.item.snoozed";
/// An Inbox item was resolved by the system.
pub const INBOX_ITEM_RESOLVED: &str = "inbox.item.resolved";
/// A snoozed Inbox item came back.
pub const INBOX_ITEM_REOPENED: &str = "inbox.item.reopened";
/// A comment was written.
pub const COMMENT_CREATED: &str = "comments.comment.created";
/// A comment was edited.
pub const COMMENT_EDITED: &str = "comments.comment.edited";
/// A comment was deleted.
pub const COMMENT_DELETED: &str = "comments.comment.deleted";
/// A comment thread was closed (resolved).
pub const COMMENT_CLOSED: &str = "comments.comment.closed";
/// A closed comment thread was reopened.
pub const COMMENT_REOPENED: &str = "comments.comment.reopened";

/// Payload of `inbox.item.created` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InboxItemCreatedV1 {
    /// The item.
    #[schemars(with = "String")]
    pub id: InboxItemId,
    /// Whose Inbox.
    #[schemars(with = "String")]
    pub recipient_id: UserId,
    /// The item's type.
    pub type_id: String,
    /// The class.
    pub class: InboxClass,
    /// The severity.
    pub severity: Severity,
    /// The group the item collapses into, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_key: Option<String>,
}

/// Payload of `inbox.item.done` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InboxItemDoneV1 {
    /// The item.
    #[schemars(with = "String")]
    pub id: InboxItemId,
    /// Whose Inbox.
    #[schemars(with = "String")]
    pub recipient_id: UserId,
    /// The item's type.
    pub type_id: String,
    /// The class.
    pub class: InboxClass,
}

/// Payload of `inbox.item.snoozed` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InboxItemSnoozedV1 {
    /// The item.
    #[schemars(with = "String")]
    pub id: InboxItemId,
    /// Whose Inbox.
    #[schemars(with = "String")]
    pub recipient_id: UserId,
    /// The item's type.
    pub type_id: String,
    /// The class.
    pub class: InboxClass,
    /// When it comes back.
    #[schemars(with = "String")]
    pub until: Timestamp,
}

/// Payload of `inbox.item.resolved` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InboxItemResolvedV1 {
    /// The item.
    #[schemars(with = "String")]
    pub id: InboxItemId,
    /// Whose Inbox.
    #[schemars(with = "String")]
    pub recipient_id: UserId,
    /// The item's type.
    pub type_id: String,
    /// The class.
    pub class: InboxClass,
    /// Why: an event type, `condition_cleared`, or a producer's reason.
    pub reason: String,
}

/// Payload of `inbox.item.reopened` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InboxItemReopenedV1 {
    /// The item.
    #[schemars(with = "String")]
    pub id: InboxItemId,
    /// Whose Inbox.
    #[schemars(with = "String")]
    pub recipient_id: UserId,
    /// The item's type.
    pub type_id: String,
    /// The class.
    pub class: InboxClass,
}

/// Payload of `comments.comment.created`, `.edited`, `.deleted`, `.closed` and `.reopened`
/// (version 1). The event's
/// subject is the commented entity; there is no body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CommentEventV1 {
    /// The comment.
    #[schemars(with = "String")]
    pub id: CommentId,
    /// The root comment it replies to.
    #[schemars(with = "Option<String>")]
    pub parent_id: Option<CommentId>,
    /// The author.
    #[schemars(with = "String")]
    pub author_user_id: UserId,
    /// People mentioned by `@handle`.
    #[schemars(with = "Vec<String>")]
    pub mentioned_user_ids: Vec<UserId>,
    /// People a reply notifies: the parent's author and the thread's other participants.
    #[schemars(with = "Vec<String>")]
    pub reply_recipient_ids: Vec<UserId>,
    /// People the subject's module wants told of a new root comment (for a board, its owner),
    /// minus the author and the mentioned. Empty on events written before 2026-11-01.
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub subject_recipient_ids: Vec<UserId>,
}
