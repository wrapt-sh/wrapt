//! Who may comment on a page (plan D3, D20, NTS-FR-90): the shell's comment service asks Notes,
//! after its own `decide(Comment)`, whether the caller's role in the page's space is at least
//! commenter. A Viewer reads and does not comment.

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_core::Ctx;
use wrapt_shell_api::{CommentPolicy, ShellError, Target};

use crate::files::LateAttachments;
use crate::page_sql::{self, Life, Which};
use crate::pages::page_role;
use crate::roles::{Need, allows};
use crate::service::Service;

/// Notes' [`CommentPolicy`], registered for the prefix `N` before the platform exists; the root
/// adapter fills `late` (the handle the attachment policy shares) when it builds the routes. An
/// unfilled handle or an unavailable store answers `Unavailable`, never a silent yes.
#[must_use]
pub fn comment_policy(late: LateAttachments) -> Arc<dyn CommentPolicy> {
    Arc::new(NotesComments(late))
}

struct NotesComments(LateAttachments);

#[async_trait]
impl CommentPolicy for NotesComments {
    #[tracing::instrument(skip_all)]
    async fn may_comment(&self, cx: &Ctx, subject: &Target) -> Result<bool, ShellError> {
        let unavailable = || ShellError::Unavailable("notes".to_owned());
        let deps = self.0.deps().ok_or_else(unavailable)?.clone();
        let service = Service::new(deps);
        let mut tx = service.begin(cx).await.map_err(|_| unavailable())?;
        let loaded = page_sql::load(
            &mut tx,
            cx.principal(),
            Which::Id(subject.id),
            Life::Live,
            false,
        )
        .await;
        let _ = tx.rollback().await;
        match loaded {
            Ok(Some(loaded)) => Ok(allows(
                page_role(cx.principal(), &loaded.space),
                Need::Comment,
            )),
            // Not a readable live page: nothing to comment on.
            Ok(None) => Ok(false),
            Err(_) => Err(unavailable()),
        }
    }
}
