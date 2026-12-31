//! The Boards service trait (plan BD1b tasks 4 and 5).

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::{Ctx, Version};

use crate::{
    AddBoardMember, BoardFolder, BoardFolderPatch, BoardJson, BoardMember, BoardMemberPatch,
    BoardPage, BoardPatch, BoardRecord, BoardShortcuts, BoardTemplate, BoardVersion,
    BoardVersionDetail, BoardsError, CreateBoard, CreateBoardFolder, DuplicateBoard, ListBoards,
    RestoreOutcome, SaveAsTemplate, SaveFrameAsTemplate, ViewerHistory, ViewerRange,
};

/// The Boards service. Every method authorizes the caller itself (ADR-0009) and fails with
/// [`BoardsError::Disabled`] while `boards.enabled` is off. A board is named by key (`B-12`) or
/// id.
///
/// The document (items, edits) is not part of this trait: it is reached through the
/// collaboration socket and, for agents, the tools of BD6.
#[wrapt_core::contract]
#[async_trait]
pub trait BoardsService: Send + Sync {
    /// Lists the boards the caller can see.
    async fn list(&self, cx: &Ctx, query: ListBoards) -> Result<BoardPage, BoardsError>;

    /// Reads a board.
    async fn get(&self, cx: &Ctx, key: &str) -> Result<BoardRecord, BoardsError>;

    /// Creates a board owned by the caller: blank, or from `input.template`.
    async fn create(&self, cx: &Ctx, input: CreateBoard) -> Result<BoardRecord, BoardsError>;

    /// Changes a board's title, description (editors) or sharing settings (the owner).
    async fn update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: BoardPatch,
        expected: Option<Version>,
    ) -> Result<BoardRecord, BoardsError>;

    /// Lists the owner and the member rows.
    async fn members(&self, cx: &Ctx, key: &str) -> Result<Vec<BoardMember>, BoardsError>;

    /// Adds a member (the owner).
    async fn add_member(
        &self,
        cx: &Ctx,
        key: &str,
        input: AddBoardMember,
    ) -> Result<BoardMember, BoardsError>;

    /// Changes a member's role (the owner; the board keeps its owner).
    async fn update_member(
        &self,
        cx: &Ctx,
        key: &str,
        principal: Uuid,
        patch: BoardMemberPatch,
    ) -> Result<BoardMember, BoardsError>;

    /// Removes a member (the owner, or a member leaving).
    async fn remove_member(&self, cx: &Ctx, key: &str, principal: Uuid) -> Result<(), BoardsError>;

    /// Stars or unstars a board for the caller. It changes neither the version nor the edit
    /// time.
    async fn star(&self, cx: &Ctx, key: &str, starred: bool) -> Result<(), BoardsError>;

    /// Records that the caller opened the board now. It changes neither the version nor the
    /// edit time.
    async fn opened(&self, cx: &Ctx, key: &str) -> Result<(), BoardsError>;

    /// Copies a board, document included, into a new board owned by the caller.
    async fn duplicate(
        &self,
        cx: &Ctx,
        key: &str,
        input: DuplicateBoard,
    ) -> Result<BoardRecord, BoardsError>;

    /// Archives a board (reversible; it stays resolvable). The owner.
    async fn archive(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<BoardRecord, BoardsError>;

    /// Brings an archived board back. The owner.
    async fn unarchive(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<BoardRecord, BoardsError>;

    /// Moves a board to the trash: restorable for 30 days, then purged. The owner.
    async fn delete(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<(), BoardsError>;

    /// Restores a board from the trash. The owner.
    async fn restore(&self, cx: &Ctx, key: &str) -> Result<BoardRecord, BoardsError>;

    /// Lists a board's versions, newest first.
    async fn versions(&self, cx: &Ctx, key: &str) -> Result<Vec<BoardVersion>, BoardsError>;

    /// Reads one version with its saved items, for a preview (anyone who reads the board).
    async fn version(
        &self,
        cx: &Ctx,
        key: &str,
        version: Uuid,
    ) -> Result<BoardVersionDetail, BoardsError>;

    /// Sets the board's thumbnail to `file_id` (editors; agents never). It changes neither the
    /// version nor the edit time and emits no event. The previous thumbnail file is retired.
    async fn set_thumbnail(
        &self,
        cx: &Ctx,
        key: &str,
        file_id: Uuid,
    ) -> Result<BoardRecord, BoardsError>;

    /// Saves a named version of the document now (editors; at most 100 per board).
    async fn create_version(
        &self,
        cx: &Ctx,
        key: &str,
        label: &str,
    ) -> Result<BoardVersion, BoardsError>;

    /// Deletes a version (editors).
    async fn delete_version(&self, cx: &Ctx, key: &str, version: Uuid) -> Result<(), BoardsError>;

    /// Restores a version as one forward change of the live document (editors).
    async fn restore_version(
        &self,
        cx: &Ctx,
        key: &str,
        version: Uuid,
    ) -> Result<RestoreOutcome, BoardsError>;

    /// The template picker's list: the built-in templates, then the company templates the caller
    /// can see.
    async fn templates(&self, cx: &Ctx) -> Result<Vec<BoardTemplate>, BoardsError>;

    /// Saves a copy of the board as a company template (the board's owner; agents never). The
    /// board itself is unchanged. Returns the new template board.
    async fn save_as_template(
        &self,
        cx: &Ctx,
        key: &str,
        input: SaveAsTemplate,
    ) -> Result<BoardRecord, BoardsError>;

    /// The company templates that hold one frame (not listed by [`BoardsService::templates`]),
    /// the ones the caller can see.
    async fn frame_templates(&self, cx: &Ctx) -> Result<Vec<BoardTemplate>, BoardsError>;

    /// Saves one frame of the board, with its children and the connectors inside it, as a
    /// company frame template (the board's owner; agents never). A connector end outside the
    /// frame becomes a free end. `NotFound` for a missing frame, `Invalid` for an item that is
    /// not a frame.
    async fn save_frame_as_template(
        &self,
        cx: &Ctx,
        key: &str,
        input: SaveFrameAsTemplate,
    ) -> Result<BoardRecord, BoardsError>;

    /// A company template's items as portable board JSON (any reader of the template; others
    /// get `NotFound`).
    async fn template_items(&self, cx: &Ctx, key: &str) -> Result<BoardJson, BoardsError>;

    /// Lists the folders with the number of boards the caller can see in each, by name. Not
    /// for guests.
    async fn folders(
        &self,
        cx: &Ctx,
        project: Option<&str>,
    ) -> Result<Vec<BoardFolder>, BoardsError>;

    /// Creates a folder (any member; not guests). Names are unique ignoring case, 1 to 80
    /// characters, and a workspace holds at most 200 folders.
    async fn create_folder(
        &self,
        cx: &Ctx,
        input: CreateBoardFolder,
    ) -> Result<BoardFolder, BoardsError>;

    /// Renames a folder (any member; not guests).
    async fn rename_folder(
        &self,
        cx: &Ctx,
        id: Uuid,
        patch: BoardFolderPatch,
        expected: Option<Version>,
    ) -> Result<BoardFolder, BoardsError>;

    /// Deletes a folder (any member; not guests). Its boards are taken out of it, each as one
    /// change of the board (version, editor and time move).
    async fn delete_folder(
        &self,
        cx: &Ctx,
        id: Uuid,
        expected: Option<Version>,
    ) -> Result<(), BoardsError>;

    /// The caller's own shortcut overrides: an empty map when they never changed any. Not for
    /// agents' writes; any caller who can use the module reads their own.
    async fn shortcuts(&self, cx: &Ctx) -> Result<BoardShortcuts, BoardsError>;

    /// Replaces the caller's shortcut overrides with `input` (an empty map resets them to the
    /// defaults). The shape is checked (at most 64 entries, chord grammar); conflicts are the
    /// client's to check. Agents are refused.
    async fn replace_shortcuts(
        &self,
        cx: &Ctx,
        input: BoardShortcuts,
    ) -> Result<BoardShortcuts, BoardsError>;

    /// The viewer count history of a board over `range`: peaks per span, at most 96 points, no
    /// people (read access to the board).
    async fn viewer_history(
        &self,
        cx: &Ctx,
        key: &str,
        range: ViewerRange,
    ) -> Result<ViewerHistory, BoardsError>;
}
