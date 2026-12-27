//! Who may comment on a board (plan BD1b task 8, PRD-11 BRD-FR-39, C14): the shell's comment
//! service asks Boards, after its own `decide(Comment)`, whether the caller's role on the board
//! is at least commenter. A viewer reads and does not comment. Comments on a board's items carry
//! an `#itemid` anchor (ADR-0008) the shell stores; the policy sees only the subject `B-n`.

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_authz::Action;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_shell_api::{CommentPolicy, ShellError, Target};

use crate::files::LateBoards;
use crate::repo::Which;
use crate::roles::Need;
use crate::service::{Failure, Service};
use wrapt_boards_api::BoardsError;

/// Boards' [`CommentPolicy`], registered for the prefix `B`. An unfilled handle or an
/// unavailable store answers `Unavailable`, never a silent yes.
#[must_use]
pub fn comment_policy(late: LateBoards) -> Arc<dyn CommentPolicy> {
    Arc::new(BoardComments(late))
}

struct BoardComments(LateBoards);

#[async_trait]
impl CommentPolicy for BoardComments {
    #[tracing::instrument(skip_all)]
    async fn may_comment(&self, cx: &Ctx, subject: &Target) -> Result<bool, ShellError> {
        let unavailable = || ShellError::Unavailable("boards".to_owned());
        let deps = self.0.deps().ok_or_else(unavailable)?.clone();
        let service = Service::new(deps);
        service.enabled(cx).map_err(|_| unavailable())?;
        // The archived-project lookup takes a connection of its own: ask it before this
        // transaction holds one.
        let archived = service
            .archived_hint(cx, Which::Id(subject.id), Action::Comment)
            .await;
        let mut tx = service.begin(cx).await.map_err(|_| unavailable())?;
        let loaded = service
            .authorize_known(
                &mut tx,
                cx,
                Which::Id(subject.id),
                Action::Comment,
                Need::Comment,
                false,
                archived,
            )
            .await;
        let _ = tx.rollback().await;
        match loaded {
            Ok(loaded) => Ok(loaded.row.deleted_at.is_none()),
            // Not a readable live board, or a role below commenter: no comment.
            Err(Failure::Error(BoardsError::NotFound | BoardsError::Forbidden)) => Ok(false),
            Err(_) => Err(unavailable()),
        }
    }

    /// The board's owner hears of a new root comment (BRD-FR-39); the shell removes the author
    /// and the people the comment mentions. Nobody for a board the commenter cannot read.
    #[tracing::instrument(skip_all)]
    async fn recipients_of_new_comment(
        &self,
        cx: &Ctx,
        subject: &Target,
    ) -> Result<Vec<UserId>, ShellError> {
        let unavailable = || ShellError::Unavailable("boards".to_owned());
        let deps = self.0.deps().ok_or_else(unavailable)?.clone();
        let service = Service::new(deps);
        service.enabled(cx).map_err(|_| unavailable())?;
        let mut tx = service.begin(cx).await.map_err(|_| unavailable())?;
        let loaded = service
            .authorize(
                &mut tx,
                cx,
                Which::Id(subject.id),
                Action::Read,
                Need::Read,
                false,
            )
            .await;
        let _ = tx.rollback().await;
        match loaded {
            Ok(loaded) if loaded.row.deleted_at.is_none() => {
                Ok(vec![UserId::from_uuid(loaded.row.owner_id)])
            }
            Ok(_) | Err(Failure::Error(BoardsError::NotFound | BoardsError::Forbidden)) => {
                Ok(Vec::new())
            }
            Err(_) => Err(unavailable()),
        }
    }
}
