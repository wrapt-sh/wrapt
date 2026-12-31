//! Merges the Directory starts itself (ADR-0126 section 8, DR5b).

use uuid::Uuid;
use wrapt_core::Ctx;

use crate::{DirectoryError, MergeChoices, MergeDone, UnmergeDone};

/// Administrators merge two people or two organizations in the Directory, in a transaction of its
/// own. The caller must be an administrator (never an agent: agents propose) who can read and
/// write both rows; anything else is [`DirectoryError::Forbidden`] and nothing changes. The merge
/// itself is [`DirectoryWrites::merge`](crate::DirectoryWrites::merge) with a fresh merge record
/// id. It writes no plugin table: each plugin moves its own facets from the
/// `directory.*.merged` event (the CRM's consumer also updates its legacy rows).
#[wrapt_core::contract]
#[async_trait::async_trait]
pub trait DirectoryMerges: Send + Sync {
    /// Merges the person `loser` into `survivor`, applying the field `choices`.
    async fn merge_person_with(
        &self,
        cx: &Ctx,
        loser: Uuid,
        survivor: Uuid,
        choices: &MergeChoices,
    ) -> Result<MergeDone, DirectoryError>;

    /// Merges the organization `loser` into `survivor`, applying the field `choices`.
    async fn merge_organization_with(
        &self,
        cx: &Ctx,
        loser: Uuid,
        survivor: Uuid,
        choices: &MergeChoices,
    ) -> Result<MergeDone, DirectoryError>;

    /// Merges the person `loser` into `survivor` with no field choices (the survivor's values
    /// stay).
    async fn merge_person(
        &self,
        cx: &Ctx,
        loser: Uuid,
        survivor: Uuid,
    ) -> Result<MergeDone, DirectoryError> {
        self.merge_person_with(cx, loser, survivor, &MergeChoices::default())
            .await
    }

    /// Merges the organization `loser` into `survivor` with no field choices.
    async fn merge_organization(
        &self,
        cx: &Ctx,
        loser: Uuid,
        survivor: Uuid,
    ) -> Result<MergeDone, DirectoryError> {
        self.merge_organization_with(cx, loser, survivor, &MergeChoices::default())
            .await
    }

    /// Undoes the merge `merge_record` (a person's or an organization's), for 90 days after it
    /// (ADR-0126 section 8, OD4 a). Administrators only, never an agent, who can read and write
    /// both rows. What the merge moved comes back; what changed after the merge keeps its newer
    /// state and is listed in [`UnmergeDone::kept`]. It writes no plugin table: each plugin
    /// restores its own rows from `directory.person.unmerged` or `directory.organization.unmerged`.
    ///
    /// # Errors
    /// [`DirectoryError::Forbidden`]; [`DirectoryError::NotFound`] for an unknown record;
    /// [`DirectoryError::Refused`] with `already_undone`, `unmerge_unavailable` (a merge made
    /// before undo existed, or an erasure since), `unmerge_window_closed` or `unmerge_conflict`
    /// (a later merge of the survivor, or a value that now belongs to another entity: undo the
    /// later merge first), or `project_archived`.
    async fn unmerge(&self, cx: &Ctx, merge_record: Uuid) -> Result<UnmergeDone, DirectoryError>;
}
