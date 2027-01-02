//! Files on boards (plan BD1b task 8b, ADR-0014): the attachment policy for subject `B-n` and
//! the interface Boards uses to erase a purged board's files. Images dropped on the canvas are
//! files owned by the board.
//!
//! The policy runs after the files service's base check. Uploading needs the editor role (the
//! owner holds it too), at most [`MAX_FILE_BYTES`], and for an agent also the `boards:write`
//! policy `Apply` and an agent policy `direct` on the board. A viewer or commenter may read
//! files and never add or remove one.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_boards_api::{AgentPolicy, BoardsError};
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_files_api::{
    AttachmentAction, AttachmentPolicy, FilesError, Owner, OwnerErasure, PolicyDenial, RecordFiles,
};

use crate::BoardsDeps;
use crate::repo::Which;
use crate::roles::Need;
use crate::service::{Failure, Service, is_agent};

/// The most bytes of one file on a board (ADR-0014: 100 MB images).
pub const MAX_FILE_BYTES: u64 = 100 * 1024 * 1024;

/// Erasing a board's files failed; the purge is retried.
#[derive(Debug, thiserror::Error)]
#[error("cannot erase the files of the board: {0}")]
pub struct FilesEraseError(pub String);

/// What one [`FilesEraser::erase_owners`] call did: unfinished store deletions are reported, not
/// dropped.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FilesErasure {
    /// Files whose purge is claimed (this call or an earlier one).
    pub erased: u64,
    /// Files retained because of a legal hold.
    pub retained_on_hold: u64,
    /// Claimed files whose store work did not complete in this call; the files sweeper finishes
    /// them.
    pub pending: u64,
    /// The latest time any ledger entry of the erased files is tracked until.
    pub tracked_until: Option<wrapt_core::time::Timestamp>,
}

impl FilesErasure {
    /// Adds another call's outcome (counts are summed, the later `tracked_until` wins).
    pub fn merge(&mut self, other: &Self) {
        self.erased += other.erased;
        self.retained_on_hold += other.retained_on_hold;
        self.pending += other.pending;
        self.tracked_until = self.tracked_until.max(other.tracked_until);
    }
}

/// Erases every file owned by the given boards. [`board_files`] is the one over the files service.
///
/// Implementations are idempotent, keep files under a legal hold and treat store failures as
/// pending work for their own sweeper. An `Err` means the request itself could not be recorded.
pub trait FilesEraser: Send + Sync {
    /// Erases the files of `owner_ids` (board ids) and reports what is still pending.
    ///
    /// # Errors
    /// [`FilesEraseError`] when the erasure could not be recorded.
    fn erase_owners<'a>(
        &'a self,
        owner_ids: &'a [Uuid],
    ) -> BoxFuture<'a, Result<FilesErasure, FilesEraseError>>;

    /// Retires one file (a replaced or erased thumbnail): the files service purges it like an
    /// erased owner's file, keeps it under a legal hold and leaves unfinished store work to its
    /// own sweeper. Idempotent. An `Err` means the request itself could not be recorded.
    ///
    /// # Errors
    /// [`FilesEraseError`] when the retirement could not be recorded.
    fn retire<'a>(&'a self, file_id: Uuid) -> BoxFuture<'a, Result<FilesErasure, FilesEraseError>>;

    /// Whether `file_id` is a finished generated thumbnail of the board `board_key` (`B-n`): owned
    /// by that board, purpose image, named [`THUMBNAIL_FILE_NAME`] and ready. Boards stores and
    /// retires only such files, so a thumbnail id can never point at another entity's file.
    ///
    /// # Errors
    /// [`FilesEraseError`] when the files service could not be asked.
    fn is_board_thumbnail<'a>(
        &'a self,
        file_id: Uuid,
        board_key: &'a str,
    ) -> BoxFuture<'a, Result<bool, FilesEraseError>>;
}

/// The file name the web client gives a generated board thumbnail.
pub const THUMBNAIL_FILE_NAME: &str = "board-thumbnail.png";

/// The files of boards, as the files service keeps them. What Boards does here it does for itself,
/// whoever has deleted the board.
#[must_use]
pub fn board_files(files: Arc<dyn RecordFiles>, clock: Arc<dyn Clock>) -> Arc<dyn FilesEraser> {
    Arc::new(BoardFiles { files, clock })
}

struct BoardFiles {
    files: Arc<dyn RecordFiles>,
    clock: Arc<dyn Clock>,
}

impl BoardFiles {
    fn cx(&self, why: &'static str) -> Ctx {
        Ctx::system(why, self.clock.clone())
    }
}

fn done(answer: Result<OwnerErasure, FilesError>) -> Result<FilesErasure, FilesEraseError> {
    let done = answer.map_err(|e| FilesEraseError(e.to_string()))?;
    Ok(FilesErasure {
        erased: done.erased,
        retained_on_hold: done.retained_on_hold,
        pending: done.purge_pending,
        tracked_until: done.tracked_until,
    })
}

impl FilesEraser for BoardFiles {
    fn erase_owners<'a>(
        &'a self,
        owner_ids: &'a [Uuid],
    ) -> BoxFuture<'a, Result<FilesErasure, FilesEraseError>> {
        Box::pin(async move { done(self.files.erase(&self.cx("boards.purge"), owner_ids).await) })
    }

    fn retire<'a>(&'a self, file_id: Uuid) -> BoxFuture<'a, Result<FilesErasure, FilesEraseError>> {
        Box::pin(async move {
            done(
                self.files
                    .retire(&self.cx("boards.thumbnail"), file_id)
                    .await,
            )
        })
    }

    fn is_board_thumbnail<'a>(
        &'a self,
        file_id: Uuid,
        board_key: &'a str,
    ) -> BoxFuture<'a, Result<bool, FilesEraseError>> {
        Box::pin(async move {
            let cx = self.cx("boards.thumbnail");
            let asked = self
                .files
                .is_image_of(&cx, file_id, board_key, THUMBNAIL_FILE_NAME);
            asked.await.map_err(|e| FilesEraseError(e.to_string()))
        })
    }
}

/// An eraser for a process or a test that has no files service: nothing to erase.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoFiles;

impl FilesEraser for NoFiles {
    fn erase_owners<'a>(
        &'a self,
        _: &'a [Uuid],
    ) -> BoxFuture<'a, Result<FilesErasure, FilesEraseError>> {
        Box::pin(async { Ok(FilesErasure::default()) })
    }

    fn retire<'a>(&'a self, _: Uuid) -> BoxFuture<'a, Result<FilesErasure, FilesEraseError>> {
        Box::pin(async { Ok(FilesErasure::default()) })
    }

    fn is_board_thumbnail<'a>(
        &'a self,
        _: Uuid,
        _: &'a str,
    ) -> BoxFuture<'a, Result<bool, FilesEraseError>> {
        // No files service: there is nothing to check against and nothing to retire.
        Box::pin(async { Ok(true) })
    }
}

/// Boards' handle for attachment and comment authorization. The policies are registered before
/// the platform exists, so the root adapter fills the handle when it builds the routes.
#[derive(Clone, Debug, Default)]
pub struct LateBoards(Arc<OnceLock<BoardsDeps>>);

impl LateBoards {
    /// An empty handle, safe to register before the platform exists.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Fills the handle once. Returns whether this value was installed.
    pub fn set(&self, deps: BoardsDeps) -> bool {
        self.0.set(deps).is_ok()
    }

    pub(crate) fn deps(&self) -> Option<&BoardsDeps> {
        self.0.get()
    }
}

/// Boards' attachment policy, registered for the module `boards`. An unfilled handle or an
/// unavailable store fails closed with `Forbidden`: `PolicyDenial` has no unavailable variant.
#[must_use]
pub fn attachment_policy(late: LateBoards) -> Arc<dyn AttachmentPolicy> {
    attachment_policy_gated(late, Arc::new(|| true))
}

/// [`attachment_policy`] gated by the plugin's state: while `available` answers `false` every
/// upload, download and delete of a board's file is refused (PL7). The files service's own
/// erasure and purge never ask the policy, so they are not affected.
#[must_use]
pub fn attachment_policy_gated(
    late: LateBoards,
    available: crate::collab::Availability,
) -> Arc<dyn AttachmentPolicy> {
    Arc::new(BoardAttachments { late, available })
}

struct BoardAttachments {
    late: LateBoards,
    available: crate::collab::Availability,
}

fn denial(failure: &Failure) -> PolicyDenial {
    match failure {
        Failure::Error(BoardsError::NotFound) => PolicyDenial::NotFound,
        _ => PolicyDenial::Forbidden,
    }
}

#[async_trait]
impl AttachmentPolicy for BoardAttachments {
    #[tracing::instrument(skip_all)]
    async fn authorize(
        &self,
        cx: &Ctx,
        owner: &Owner,
        action: AttachmentAction,
    ) -> Result<(), PolicyDenial> {
        if !(self.available)() {
            return Err(PolicyDenial::NotFound);
        }
        let deps = self.late.deps().ok_or(PolicyDenial::Forbidden)?;
        let service = Service::new(deps.clone());
        service.enabled(cx).map_err(|_| PolicyDenial::Forbidden)?;
        if owner.module != wrapt_boards_api::MODULE {
            return Err(PolicyDenial::NotFound);
        }
        if let AttachmentAction::Upload(facts) = &action
            && facts.size > MAX_FILE_BYTES
        {
            return Err(PolicyDenial::Invalid {
                pointer: "/size".to_owned(),
                message: "A file on a board is at most 100 MB.".to_owned(),
            });
        }
        let (act, need) = match action {
            AttachmentAction::Read => (Action::Read, Need::Read),
            AttachmentAction::Upload(_) => (Action::Write, Need::Write),
            AttachmentAction::Delete => (Action::Write, Need::Write),
        };
        let hint = service.archived_hint(cx, Which::Id(owner.id), act).await;
        let mut tx = service
            .begin(cx)
            .await
            .map_err(|_| PolicyDenial::Forbidden)?;
        let loaded = service
            .authorize_known(&mut tx, cx, Which::Id(owner.id), act, need, false, hint)
            .await;
        let _ = tx.rollback().await;
        let loaded = loaded.map_err(|e| denial(&e))?;
        // The trash is not a place to attach files.
        if loaded.row.deleted_at.is_some() {
            return Err(PolicyDenial::NotFound);
        }
        if is_agent(cx) {
            match action {
                // Agents never remove a file.
                AttachmentAction::Delete => return Err(PolicyDenial::Forbidden),
                AttachmentAction::Upload(_) => {
                    let held = loaded.row.agent_policy != AgentPolicy::Direct
                        || service.agent_grant_write(cx).is_err();
                    if held {
                        return Err(PolicyDenial::Forbidden);
                    }
                }
                AttachmentAction::Read => {}
            }
        }
        Ok(())
    }
}
