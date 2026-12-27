//! The shell's own Inbox types and describers (plan D4, D10): `comments.mention` and
//! `comments.reply`.
//!
//! * `graph.user.mentioned` whose `field` is `comment:<id>` becomes a `comments.mention` for the
//!   mentioned user, about the commented entity, deduplicated by `comment:<id>`. A person who
//!   mentions themself gets nothing.
//! * `comments.comment.created` with a parent becomes a `comments.reply` for the people the
//!   event names in `reply_recipient_ids` (the parent's author and the thread's other
//!   participants, minus the author and the mentioned), grouped by thread.
//!
//! Titles name the entity by its reference and never quote a body or a title.

use std::sync::Arc;

use wrapt_core::id::UserId;
use wrapt_graph::events::{USER_MENTIONED, UserMentionedV1};
use wrapt_shell_api::events::{COMMENT_CREATED, CommentEventV1};
use wrapt_shell_api::{
    Channel, EventView, InboxClass, InboxDescriber, InboxDraft, InboxTypeSpec, Lifecycle,
    PrimaryAction, Severity,
};

use crate::ShellRegistryBuilder;

/// The Inbox type of a person mentioned in a comment.
pub const COMMENT_MENTION: &str = "comments.mention";
/// The Inbox type of a reply in a thread the person takes part in.
pub const COMMENT_REPLY: &str = "comments.reply";

/// The spec of `comments.mention`.
pub const MENTION_SPEC: InboxTypeSpec = InboxTypeSpec {
    id: COMMENT_MENTION,
    class: InboxClass::Mention,
    severity: Severity::Info,
    lifecycle: Lifecycle::Event,
    group_key: None,
    default_channels: &[
        Channel::InApp,
        Channel::EmailImmediate,
        Channel::EmailDigest,
    ],
    resolve_on: &[],
    rate_limit_per_hour: 20,
    done_allowed: true,
};

/// The spec of `comments.reply`.
pub const REPLY_SPEC: InboxTypeSpec = InboxTypeSpec {
    id: COMMENT_REPLY,
    class: InboxClass::Mention,
    severity: Severity::Info,
    lifecycle: Lifecycle::Event,
    group_key: Some("comments.reply:{thread}"),
    default_channels: &[Channel::InApp, Channel::EmailDigest],
    resolve_on: &[],
    rate_limit_per_hour: 20,
    done_allowed: true,
};

/// Adds the shell's own types and describers to `builder`.
#[must_use]
pub fn register_shell_types(builder: ShellRegistryBuilder) -> ShellRegistryBuilder {
    crate::mcp::inbox_types::register(builder)
        .inbox_type(MENTION_SPEC)
        .inbox_type(REPLY_SPEC)
        .describer(USER_MENTIONED, Arc::new(MentionDescriber))
        .describer(COMMENT_CREATED, Arc::new(ReplyDescriber))
}

/// `graph.user.mentioned` of a comment field.
pub(crate) struct MentionDescriber;

impl InboxDescriber for MentionDescriber {
    fn describe(&self, ev: &EventView) -> Vec<InboxDraft> {
        if ev.event_type != USER_MENTIONED {
            return Vec::new();
        }
        let Ok(p) = serde_json::from_value::<UserMentionedV1>(ev.payload.clone()) else {
            return Vec::new();
        };
        let Some(comment) = p.field.strip_prefix("comment:") else {
            return Vec::new();
        };
        let user = UserId::from_uuid(p.user_id);
        if user == ev.actor.user_id() {
            return Vec::new();
        }
        vec![InboxDraft {
            project_id: None,
            type_id: COMMENT_MENTION.to_owned(),
            recipients: vec![user],
            subject_ref: Some(ev.subject_ref.clone()),
            source_ref: Some(format!("comment:{comment}")),
            title: format!("You were mentioned in a comment on {}", ev.subject_ref),
            body_md: String::new(),
            due_at: None,
            group_vars: Default::default(),
            primary_action: PrimaryAction::Reply,
            dedupe_key: Some(format!("comment:{comment}")),
            test: false,
        }]
    }
}

/// `comments.comment.created` of a reply.
pub(crate) struct ReplyDescriber;

impl InboxDescriber for ReplyDescriber {
    fn describe(&self, ev: &EventView) -> Vec<InboxDraft> {
        if ev.event_type != COMMENT_CREATED {
            return Vec::new();
        }
        let Ok(p) = serde_json::from_value::<CommentEventV1>(ev.payload.clone()) else {
            return Vec::new();
        };
        let Some(thread) = p.parent_id else {
            return Vec::new();
        };
        if p.reply_recipient_ids.is_empty() {
            return Vec::new();
        }
        vec![InboxDraft {
            project_id: None,
            type_id: COMMENT_REPLY.to_owned(),
            recipients: p.reply_recipient_ids,
            subject_ref: Some(ev.subject_ref.clone()),
            source_ref: Some(format!("comment:{}", p.id)),
            title: format!("New reply in a thread on {}", ev.subject_ref),
            body_md: String::new(),
            due_at: None,
            group_vars: [("thread".to_owned(), thread.to_string())].into(),
            primary_action: PrimaryAction::Reply,
            dedupe_key: Some(format!("comment:{}", p.id)),
            test: false,
        }]
    }
}
