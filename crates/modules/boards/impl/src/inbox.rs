//! The Boards Inbox vocabulary (plan BD1b task 8, PRD-11 section 10, module author guide
//! section 5):
//!
//! * `boards.shared` (event class): a board was shared with you, raised by
//!   `boards.board.shared` for the member a `member_added` change names.
//!
//! * `boards.comment` (event class): a new root comment on a board, raised for the board's owner
//!   (BRD-FR-39). A describer is pure and the comment event names no owner, so the shell asks
//!   Boards' `CommentPolicy::recipients_of_new_comment` when it writes the comment and carries
//!   the answer, minus the author and the mentioned, in `subject_recipient_ids`; this describer
//!   turns those people into items.
//!
//! Mentions in a comment on a board are the shell's own `comments.mention` and replies its
//! `comments.reply`. One more PRD-11 item is not raised here and is a follow-up: mentions in item
//! text (the projection does not yet write user mentions for items).
//!
//! The describer is pure: it names the board by key, never by title or text, and the shell drops
//! a recipient who cannot read the board.

use std::sync::Arc;

use wrapt_boards_api::{BoardSharedV1, PREFIX};
use wrapt_core::id::UserId;
use wrapt_shell_api::events::{COMMENT_CREATED, CommentEventV1};
use wrapt_shell_api::{
    Channel, EventView, InboxClass, InboxDescriber, InboxDraft, InboxTypeSpec, Lifecycle,
    PrimaryAction, Severity,
};

/// The type id of "a board was shared with you".
pub const SHARED: &str = "boards.shared";
/// The type id of "a new comment on your board".
pub const COMMENTED: &str = "boards.comment";

const BOARD_SHARED: &str = "boards.board.shared";

fn spec(id: &'static str, class: InboxClass) -> InboxTypeSpec {
    InboxTypeSpec {
        id,
        class,
        severity: Severity::Info,
        lifecycle: Lifecycle::Event,
        group_key: None,
        default_channels: &[Channel::InApp, Channel::EmailDigest],
        resolve_on: &[],
        rate_limit_per_hour: 20,
        done_allowed: true,
    }
}

/// The Boards Inbox types, registered by the shell adapter before its registry is built.
#[must_use]
pub fn inbox_types() -> Vec<InboxTypeSpec> {
    vec![
        spec(SHARED, InboxClass::Mention),
        spec(COMMENTED, InboxClass::Mention),
    ]
}

/// The describers of the events the Inbox listens to for Boards.
#[must_use]
pub fn inbox_describers() -> Vec<(&'static str, Arc<dyn InboxDescriber>)> {
    vec![
        (BOARD_SHARED, Arc::new(Shared) as Arc<dyn InboxDescriber>),
        (
            COMMENT_CREATED,
            Arc::new(Commented) as Arc<dyn InboxDescriber>,
        ),
    ]
}

fn is_board(event: &EventView) -> bool {
    event.subject_ref.to_string().split('-').next() == Some(PREFIX.as_str())
}

struct Shared;

impl InboxDescriber for Shared {
    fn describe(&self, event: &EventView) -> Vec<InboxDraft> {
        if event.event_type != BOARD_SHARED || !is_board(event) {
            return Vec::new();
        }
        let Ok(shared) = serde_json::from_value::<BoardSharedV1>(event.payload.clone()) else {
            return Vec::new();
        };
        let Some(member) = shared.member else {
            return Vec::new();
        };
        // Sharing with yourself raises nothing; only a new member is told.
        if shared.reason != "member_added" || member == event.actor.user_id().as_uuid() {
            return Vec::new();
        }
        let key = &event.subject_ref;
        vec![InboxDraft {
            project_id: None,
            type_id: SHARED.to_owned(),
            recipients: vec![UserId::from_uuid(member)],
            subject_ref: Some(key.clone()),
            source_ref: None,
            title: format!("[[{key}]] was shared with you"),
            body_md: String::new(),
            due_at: None,
            group_vars: Default::default(),
            primary_action: PrimaryAction::Open,
            dedupe_key: Some(format!("{SHARED}:{}:{member}", event.subject_id)),
            test: false,
        }]
    }
}

struct Commented;

impl InboxDescriber for Commented {
    fn describe(&self, event: &EventView) -> Vec<InboxDraft> {
        if event.event_type != COMMENT_CREATED || !is_board(event) {
            return Vec::new();
        }
        let Ok(comment) = serde_json::from_value::<CommentEventV1>(event.payload.clone()) else {
            return Vec::new();
        };
        // Replies tell their thread through the shell's `comments.reply`.
        if comment.parent_id.is_some() || comment.subject_recipient_ids.is_empty() {
            return Vec::new();
        }
        let key = &event.subject_ref;
        vec![InboxDraft {
            project_id: None,
            type_id: COMMENTED.to_owned(),
            recipients: comment.subject_recipient_ids,
            subject_ref: Some(key.clone()),
            source_ref: Some(format!("comment:{}", comment.id)),
            title: format!("New comment on [[{key}]]"),
            body_md: String::new(),
            due_at: None,
            group_vars: Default::default(),
            primary_action: PrimaryAction::Open,
            dedupe_key: Some(format!("{COMMENTED}:{}", comment.id)),
            test: false,
        }]
    }
}
