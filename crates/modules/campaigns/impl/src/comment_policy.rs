//! Who may comment on a campaign (PL7): the shell's comment service has already decided the
//! caller's `Comment` action against the campaign's access, so this policy only says yes. It
//! exists so that the shell's plugin gate knows the `MC` prefix belongs to Campaigns: while the
//! plugin is not enabled the shell answers `Unavailable` (503) for a comment on a retained
//! campaign without asking the module.

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_core::Ctx;
use wrapt_shell_api::{CommentPolicy, ShellError, Target};

/// The Campaigns comment policy, for the shell registry under the `MC` prefix.
#[must_use]
pub fn comment_policy() -> Arc<dyn CommentPolicy> {
    Arc::new(Comments)
}

struct Comments;

#[async_trait]
impl CommentPolicy for Comments {
    async fn may_comment(&self, _cx: &Ctx, _subject: &Target) -> Result<bool, ShellError> {
        Ok(true)
    }
}
