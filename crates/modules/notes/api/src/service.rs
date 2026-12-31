//! The Notes service trait (plan D1).

use async_trait::async_trait;
use wrapt_core::id::UserId;
use wrapt_core::{Ctx, Version};

use crate::{
    AddMember, AgentEditRecord, AttachNote, ChangedSince, ContentFormat, ContentRead,
    ContentRequest, CreateNote, CreateSpace, EditOutcome, EditRequest, MemberPatch, MoveNote, Note,
    NoteChange, NoteContent, NoteExport, NotePatch, NotesError, RevertOutcome, Space, SpaceId,
    SpaceMember, SpacePatch, TrashedNote, TreeNode,
};

/// The Notes service. Every method authorizes the caller itself (ADR-0009) and fails with
/// [`NotesError::Disabled`] while `notes.enabled` is off.
///
/// The space, member and page methods are built (Groups C and D). The content and edit methods
/// are declared so the contract is fixed; until their groups land they answer
/// [`NotesError::Unavailable`].
#[wrapt_core::contract]
#[async_trait]
pub trait NotesService: Send + Sync {
    /// Lists the spaces the caller can see; creates the caller's private space on first call.
    async fn list_spaces(&self, cx: &Ctx) -> Result<Vec<Space>, NotesError>;

    /// Creates a space: admins a workspace space, members a restricted space (they become its
    /// admin).
    async fn create_space(&self, cx: &Ctx, input: CreateSpace) -> Result<Space, NotesError>;

    /// Changes a space's settings (space admins).
    async fn update_space(
        &self,
        cx: &Ctx,
        id: SpaceId,
        patch: SpacePatch,
        expected: Option<Version>,
    ) -> Result<Space, NotesError>;

    /// Archives a space that holds no live or trashed pages.
    async fn archive_space(
        &self,
        cx: &Ctx,
        id: SpaceId,
        expected: Option<Version>,
    ) -> Result<Space, NotesError>;

    /// Lists a space's member rows.
    async fn list_members(&self, cx: &Ctx, id: SpaceId) -> Result<Vec<SpaceMember>, NotesError>;

    /// Adds a member (space admins).
    async fn add_member(
        &self,
        cx: &Ctx,
        id: SpaceId,
        input: AddMember,
    ) -> Result<SpaceMember, NotesError>;

    /// Changes a member's role (space admins; a space keeps one admin).
    async fn update_member(
        &self,
        cx: &Ctx,
        id: SpaceId,
        user: UserId,
        patch: MemberPatch,
    ) -> Result<SpaceMember, NotesError>;

    /// Removes a member (space admins, or a member leaving; a space keeps one admin).
    async fn remove_member(&self, cx: &Ctx, id: SpaceId, user: UserId) -> Result<(), NotesError>;

    /// Reads a page by key or id.
    async fn get(&self, cx: &Ctx, key: &str) -> Result<Note, NotesError>;

    /// Creates a page.
    async fn create(&self, cx: &Ctx, input: CreateNote) -> Result<Note, NotesError>;

    /// Changes a page's title, icon or agent policy.
    async fn update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: NotePatch,
        expected: Option<Version>,
    ) -> Result<Note, NotesError>;

    /// Moves a page and its subtree.
    async fn move_note(&self, cx: &Ctx, key: &str, input: MoveNote) -> Result<Note, NotesError>;

    /// Trashes a page and its live subtree.
    async fn trash(&self, cx: &Ctx, key: &str) -> Result<(), NotesError>;

    /// Restores a trashed page and its batch.
    async fn restore(&self, cx: &Ctx, key: &str) -> Result<Note, NotesError>;

    /// Attaches a page to an entity.
    async fn attach(&self, cx: &Ctx, key: &str, input: AttachNote) -> Result<Note, NotesError>;

    /// Detaches a page from an entity.
    async fn detach(&self, cx: &Ctx, key: &str, input: AttachNote) -> Result<Note, NotesError>;

    /// The live pages of a space as a tree.
    async fn tree(&self, cx: &Ctx, space: SpaceId) -> Result<Vec<TreeNode>, NotesError>;

    /// The pages attached to `reference`, for other modules (contract C9).
    async fn list_attached(&self, cx: &Ctx, reference: &str) -> Result<Vec<Note>, NotesError>;

    /// Lists the trashed pages (batch roots) the caller can read, newest first.
    async fn trash_list(&self, cx: &Ctx) -> Result<Vec<TrashedNote>, NotesError>;

    /// Reads a page's body: the whole Markdown (up to one window) or ProseMirror JSON.
    async fn content(
        &self,
        cx: &Ctx,
        key: &str,
        format: ContentFormat,
    ) -> Result<NoteContent, NotesError>;

    /// [`content`](Self::content) with windows, sections, block ids and `min_version` (plan D16),
    /// and what the HTTP layer needs for the `ETag`.
    async fn read_content(
        &self,
        cx: &Ctx,
        key: &str,
        request: ContentRequest,
    ) -> Result<ContentRead, NotesError>;

    /// The page as a Markdown document with front matter.
    async fn export(&self, cx: &Ctx, key: &str) -> Result<NoteExport, NotesError>;

    /// Applies targeted Markdown operations. (Group H.)
    async fn edit(
        &self,
        cx: &Ctx,
        key: &str,
        input: EditRequest,
    ) -> Result<EditOutcome, NotesError>;

    /// Lists a page's recorded agent edits. (Group H.)
    async fn edits(&self, cx: &Ctx, key: &str) -> Result<Vec<AgentEditRecord>, NotesError>;

    /// Reverts a recorded agent edit. (Group H.)
    async fn revert_edit(
        &self,
        cx: &Ctx,
        key: &str,
        edit: uuid::Uuid,
    ) -> Result<RevertOutcome, NotesError>;

    /// Pages changed at or after `q.since`, newest `updated_at` first, for digests and other
    /// read-only summaries: live pages (not trashed) the caller can read.
    ///
    /// # Errors
    /// `Invalid` when `limit` is 0 or above 200; `Disabled` or `Unavailable` as for any call.
    async fn changed_since(&self, cx: &Ctx, q: ChangedSince)
    -> Result<Vec<NoteChange>, NotesError>;
}
