//! What the module that owns a record does with the files of it, whoever uploaded them.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};

use crate::error::FilesError;

/// What became of files that were to be deleted for good.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OwnerErasure {
    /// Files whose purge is claimed (this call or an earlier one): redacted and being deleted.
    pub erased: u64,
    /// Files retained because of a legal hold. Nothing of theirs was touched.
    pub retained_on_hold: u64,
    /// Claimed files (and listings) whose store work did not complete in this call; the ledger
    /// and the sweeper finish them.
    pub purge_pending: u64,
    /// The latest time any ledger entry of the erased files is tracked until (the staging key of
    /// a still-valid upload URL, plus `settle`); `None` when nothing is tracked any more.
    pub tracked_until: Option<Timestamp>,
}

/// The files of a module's own records, when the module itself works on them and no person does:
/// the record is deleted for good, or a picture of it is made anew. Only for a system caller, or
/// for a plugin that asks for itself and only about records of its own.
#[wrapt_core::contract(remote = "record-files")]
#[async_trait]
pub trait RecordFiles: Send + Sync {
    /// Deletes every file of the records `owners` for good. A file under a legal hold stays, and
    /// what the store does not finish at once is finished later. Idempotent.
    async fn erase(&self, cx: &Ctx, owners: &[Uuid]) -> Result<OwnerErasure, FilesError>;

    /// Deletes one file for good, in the same way as [`erase`](Self::erase). Idempotent.
    async fn retire(&self, cx: &Ctx, file: Uuid) -> Result<OwnerErasure, FilesError>;

    /// Whether `file` is a finished image of the record `owner` (such as `B-7`) with this name.
    /// Ask before storing an id that a browser sends: it could be anybody's file.
    async fn is_image_of(
        &self,
        cx: &Ctx,
        file: Uuid,
        owner: &str,
        filename: &str,
    ) -> Result<bool, FilesError>;
}
