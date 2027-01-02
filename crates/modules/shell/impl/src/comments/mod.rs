//! Comments (plan D10): the service behind `/api/v1/comments`, `@handle` extraction, the
//! shell's own Inbox types for mentions and replies, the activity describer and the subject's
//! lifecycle.

mod activity;
mod counts;
mod describers;
mod lifecycle;
mod mentions;
mod repo;
mod service;

use std::sync::Arc;

pub(crate) use activity::CommentActivity;
pub use counts::comment_counts;
pub use describers::{COMMENT_MENTION, COMMENT_REPLY};

/// Registers the shell Inbox types, including exact-key proposal requests.
#[must_use]
pub fn register_shell_types(builder: crate::ShellRegistryBuilder) -> crate::ShellRegistryBuilder {
    crate::review::inbox::register(describers::register_shell_types(builder))
}
pub use lifecycle::{COMMENTS_MERGED, comments_merged_consumer, delete_comments_of_gone_subjects};
pub(crate) use service::{
    DEFAULT_LIMIT, MAX_BODY_BYTES, MAX_LIMIT, Store, comment_cursor, decode_cursor,
};

use wrapt_shell_api::CommentService;

use crate::ShellDeps;

/// The [`CommentService`] other modules, agents and the HTTP layer call.
#[must_use]
pub fn comment_service(deps: ShellDeps) -> Arc<dyn CommentService> {
    Arc::new(Store { deps })
}
