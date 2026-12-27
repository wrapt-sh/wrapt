//! `FakeBoards`: an in-memory [`BoardsService`] for the tests of modules that call Boards
//! (cargo feature `fake`; ADR-0002 keeps consumers off the implementation crate).
//!
//! It keeps the rules a caller can observe: the effective role of the caller (owner, member
//! rows, `org_role` on `org` boards, admins own `org` boards, guests only by rows), `NotFound`
//! for a board the caller cannot see and `Forbidden` for one they can, the owner-only sharing
//! fields, `If-Match` versions, archive and trash, stars, versions, company templates and the
//! input checks. The `wrapt-boards` tests run the same journeys against this fake and the real
//! service.
//!
//! What it does not model, because it has no documents, identities or agent grants: items and
//! templates built from item files (the built-in templates are not listed and `template` on
//! create is refused as `Unavailable`), restore of a version (no change to report), the module
//! kill switch, data classes, agent policies and token scopes.

use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;

use async_trait::async_trait;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::Timestamp;
use wrapt_core::{Ctx, FieldError, Version};

use crate::{
    AddBoardMember, AgentPolicy, BoardFilter, BoardFolder, BoardFolderPatch, BoardId, BoardJson,
    BoardMember, BoardMemberPatch, BoardPage, BoardPatch, BoardRecord, BoardRole, BoardShortcuts,
    BoardSort, BoardTemplate, BoardVersion, BoardVersionDetail, BoardVisibility, BoardsError,
    BoardsService, CreateBoard, CreateBoardFolder, DuplicateBoard, FolderFilter, ListBoards,
    MAX_DESCRIPTION, MAX_FOLDER_NAME, MAX_FOLDERS, MAX_TITLE, MAX_VERSIONS, RestoreOutcome,
    SaveAsTemplate, SaveFrameAsTemplate, TRASH_DAYS, TemplateKind, TemplateShape, VersionKind,
    ViewerHistory, ViewerRange, check_shortcuts,
};

/// One stored board.
#[derive(Clone)]
struct Stored {
    record: BoardRecord,
    members: Vec<BoardMember>,
    starred_by: BTreeSet<Uuid>,
    opened: HashMap<Uuid, Timestamp>,
    versions: Vec<BoardVersion>,
}

/// One stored folder.
#[derive(Clone)]
struct StoredFolder {
    id: Uuid,
    name: String,
    version: Version,
    created_at: Timestamp,
    updated_at: Timestamp,
}

#[derive(Default)]
struct State {
    next: u64,
    boards: Vec<Stored>,
    folders: Vec<StoredFolder>,
    shortcuts: std::collections::BTreeMap<Uuid, BoardShortcuts>,
}

/// An in-memory [`BoardsService`].
#[derive(Default)]
pub struct FakeBoards {
    state: Mutex<State>,
}

impl std::fmt::Debug for FakeBoards {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeBoards").finish_non_exhaustive()
    }
}

fn invalid(pointer: &str, code: &str, message: &str) -> BoardsError {
    BoardsError::Invalid(vec![FieldError::new(pointer, code, message)])
}

fn check_title(title: &str) -> Result<String, BoardsError> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return Err(invalid(
            "/title",
            "too_short",
            "The title must not be blank.",
        ));
    }
    if trimmed.chars().count() > MAX_TITLE {
        return Err(invalid(
            "/title",
            "too_long",
            "The title must be at most 255 characters.",
        ));
    }
    Ok(trimmed.to_owned())
}

fn check_description(description: &str) -> Result<(), BoardsError> {
    if description.chars().count() > MAX_DESCRIPTION {
        return Err(invalid(
            "/description",
            "too_long",
            "The description must be at most 10,000 characters.",
        ));
    }
    Ok(())
}

fn check_org_role(role: BoardRole) -> Result<(), BoardsError> {
    if role.is_org_role() {
        Ok(())
    } else {
        Err(invalid(
            "/org_role",
            "invalid",
            "The role of everyone is viewer, commenter or editor.",
        ))
    }
}

fn check_folder_name(name: &str) -> Result<String, BoardsError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(invalid("/name", "too_short", "The name must not be blank."));
    }
    if trimmed.chars().count() > MAX_FOLDER_NAME {
        return Err(invalid(
            "/name",
            "too_long",
            "The name must be at most 80 characters.",
        ));
    }
    Ok(trimmed.to_owned())
}

/// Folders are for members; guests are refused.
fn members_only(cx: &Ctx) -> Result<(), BoardsError> {
    if cx.principal().role == Role::Guest {
        Err(BoardsError::Forbidden)
    } else {
        Ok(())
    }
}

fn parse_number(key: &str) -> Option<u64> {
    key.strip_prefix("B-")?
        .parse::<u64>()
        .ok()
        .filter(|n| *n >= 1)
}

fn effective_role(principal: &Principal, board: &Stored) -> Option<BoardRole> {
    if principal.is_system() {
        return Some(BoardRole::Owner);
    }
    let user = principal.user_id.as_uuid();
    let mut role = (board.record.owner_id.as_uuid() == user).then_some(BoardRole::Owner);
    for member in &board.members {
        if principal.principal_ids.contains(&member.principal) {
            role = role.max(Some(member.role));
        }
    }
    if principal.role == Role::Guest {
        return role.map(|r| r.min(BoardRole::Editor));
    }
    if board.record.visibility == BoardVisibility::Org {
        if principal.role == Role::Admin {
            return Some(BoardRole::Owner);
        }
        role = role.max(Some(board.record.org_role));
    }
    role
}

fn me(cx: &Ctx) -> Uuid {
    cx.principal().user_id.as_uuid()
}

impl State {
    /// The index of the board `key` names, when the caller may see it (a trashed board only
    /// the owner sees), and the caller's role.
    fn find(&self, cx: &Ctx, key: &str) -> Result<(usize, BoardRole), BoardsError> {
        let number = parse_number(key).ok_or(BoardsError::NotFound)?;
        let index = self
            .boards
            .iter()
            .position(|b| b.record.key == format!("B-{number}"))
            .ok_or(BoardsError::NotFound)?;
        let board = &self.boards[index];
        let role = effective_role(cx.principal(), board).ok_or(BoardsError::NotFound)?;
        if board.record.deleted_at.is_some() && role < BoardRole::Owner {
            return Err(BoardsError::NotFound);
        }
        Ok((index, role))
    }

    fn authorize(
        &self,
        cx: &Ctx,
        key: &str,
        need: BoardRole,
    ) -> Result<(usize, BoardRole), BoardsError> {
        let (index, role) = self.find(cx, key)?;
        if role < need {
            return Err(BoardsError::Forbidden);
        }
        // A company template is edited by its owner and admins only.
        if self.boards[index].record.is_template
            && need == BoardRole::Editor
            && role < BoardRole::Owner
        {
            return Err(BoardsError::Forbidden);
        }
        Ok((index, role))
    }

    fn folder_index(&self, id: Uuid) -> Result<usize, BoardsError> {
        self.folders
            .iter()
            .position(|f| f.id == id)
            .ok_or(BoardsError::NotFound)
    }

    fn name_taken(&self, name: &str, except: Option<Uuid>) -> bool {
        let lower = name.to_lowercase();
        self.folders
            .iter()
            .any(|f| Some(f.id) != except && f.name.to_lowercase() == lower)
    }

    fn folder_view(&self, index: usize, cx: &Ctx) -> BoardFolder {
        let f = &self.folders[index];
        let board_count = self
            .boards
            .iter()
            .filter(|b| {
                let r = &b.record;
                r.folder_id == Some(f.id)
                    && r.deleted_at.is_none()
                    && r.archived_at.is_none()
                    && !r.is_template
                    && effective_role(cx.principal(), b).is_some()
            })
            .count();
        BoardFolder {
            id: f.id,
            name: f.name.clone(),
            version: f.version,
            board_count: i64::try_from(board_count).unwrap_or(i64::MAX),
            created_at: f.created_at,
            updated_at: f.updated_at,
            project_id: None,
        }
    }

    fn live(&self, index: usize) -> Result<(), BoardsError> {
        if self.boards[index].record.deleted_at.is_some() {
            Err(BoardsError::NotFound)
        } else {
            Ok(())
        }
    }

    fn view(&self, index: usize, cx: &Ctx, role: Option<BoardRole>) -> BoardRecord {
        let board = &self.boards[index];
        let user = me(cx);
        BoardRecord {
            my_role: role,
            starred: board.starred_by.contains(&user),
            last_opened_at: board.opened.get(&user).copied(),
            ..board.record.clone()
        }
    }

    fn stale(&self, index: usize, expected: Option<Version>) -> Result<(), BoardsError> {
        match expected.filter(|e| *e != self.boards[index].record.version) {
            Some(_) => Err(BoardsError::VersionConflict {
                current: self.boards[index].record.version,
            }),
            None => Ok(()),
        }
    }

    /// Stamps a saved change: the version moves, the editor and time are recorded.
    fn touch(&mut self, index: usize, cx: &Ctx) {
        let record = &mut self.boards[index].record;
        record.version = record.version.next().unwrap_or(record.version);
        record.updated_at = cx.now();
        record.updated_by = cx.principal().user_id;
    }

    fn insert(&mut self, cx: &Ctx, spec: NewBoard) -> usize {
        self.next += 1;
        let number = self.next;
        let key = format!("B-{number}");
        let now = cx.now();
        let user = cx.principal().user_id;
        let record = BoardRecord {
            id: BoardId::from_uuid(Uuid::from_u128(
                0x0190_0000_0000_7000_8000_0000_0000_0000 + u128::from(number),
            )),
            reference: key.clone(),
            key,
            version: Version::INITIAL,
            title: spec.title,
            description: spec.description,
            owner_id: user,
            visibility: spec.visibility,
            org_role: spec.org_role,
            agent_policy: AgentPolicy::Direct,
            data_class: None,
            is_template: spec.template.is_some(),
            template_scope: spec.template.as_ref().map(|_| "company".to_owned()),
            template_category: spec.template,
            source: spec.source,
            thumbnail_file_id: None,
            folder_id: None,
            item_count: 0,
            my_role: Some(BoardRole::Owner),
            starred: false,
            last_opened_at: None,
            created_at: now,
            created_by: user,
            updated_at: now,
            updated_by: user,
            archived_at: None,
            deleted_at: None,
            project_id: None,
        };
        // The owner is a member row too, as in the real store.
        let mut members = vec![BoardMember {
            principal: user.as_uuid(),
            role: BoardRole::Owner,
            created_at: now,
            created_by: user,
        }];
        members.extend(spec.members);
        self.boards.push(Stored {
            record,
            members,
            starred_by: BTreeSet::new(),
            opened: HashMap::new(),
            versions: Vec::new(),
        });
        self.boards.len() - 1
    }
}

struct NewBoard {
    title: String,
    description: String,
    visibility: BoardVisibility,
    org_role: BoardRole,
    source: Option<serde_json::Value>,
    members: Vec<BoardMember>,
    template: Option<String>,
}

impl FakeBoards {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, State>, BoardsError> {
        self.state.lock().map_err(|_| BoardsError::Unavailable)
    }
}

#[async_trait]
impl BoardsService for FakeBoards {
    async fn list(&self, cx: &Ctx, query: ListBoards) -> Result<BoardPage, BoardsError> {
        let state = self.lock()?;
        let limit = query.limit.unwrap_or(50);
        if !(1..=200).contains(&limit) {
            return Err(invalid("/limit", "out_of_range", "The limit is 1 to 200."));
        }
        let offset = match query.cursor.as_deref() {
            None => 0_usize,
            Some(cursor) => cursor
                .strip_prefix('o')
                .and_then(|n| n.parse::<usize>().ok())
                .ok_or_else(|| invalid("/cursor", "invalid", "The cursor is not valid."))?,
        };
        let user = me(cx);
        let needle = query
            .q
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_lowercase);
        let mut found: Vec<(usize, BoardRole)> = Vec::new();
        for (index, board) in state.boards.iter().enumerate() {
            let Some(role) = effective_role(cx.principal(), board) else {
                continue;
            };
            let r = &board.record;
            let live = r.deleted_at.is_none() && r.archived_at.is_none();
            let keep = match query.filter {
                BoardFilter::All => live && !r.is_template,
                BoardFilter::Mine => live && !r.is_template && r.owner_id.as_uuid() == user,
                BoardFilter::Starred => live && board.starred_by.contains(&user),
                BoardFilter::Templates => live && r.is_template,
                BoardFilter::Archived => r.deleted_at.is_none() && r.archived_at.is_some(),
                BoardFilter::Trash => r.deleted_at.is_some() && role == BoardRole::Owner,
            };
            let filed = match query.folder {
                None => true,
                Some(FolderFilter::Unfiled) => r.folder_id.is_none(),
                Some(FolderFilter::In(id)) => r.folder_id == Some(id),
            };
            let named = needle
                .as_ref()
                .is_none_or(|n| r.title.to_lowercase().contains(n));
            if keep && named && filed {
                found.push((index, role));
            }
        }
        let key = |index: usize| {
            let board = &state.boards[index];
            let r = &board.record;
            (
                board.opened.get(&user).copied().unwrap_or(r.updated_at),
                r.updated_at,
                r.created_at,
                r.title.to_lowercase(),
                index,
            )
        };
        match query.sort {
            BoardSort::Opened => {
                found.sort_by(|a, b| key(b.0).0.cmp(&key(a.0).0).then(b.0.cmp(&a.0)));
            }
            BoardSort::Edited => {
                found.sort_by(|a, b| key(b.0).1.cmp(&key(a.0).1).then(b.0.cmp(&a.0)));
            }
            BoardSort::Created => {
                found.sort_by(|a, b| key(b.0).2.cmp(&key(a.0).2).then(b.0.cmp(&a.0)));
            }
            BoardSort::Title => {
                found.sort_by(|a, b| key(a.0).3.cmp(&key(b.0).3).then(a.0.cmp(&b.0)));
            }
        }
        let limit = limit as usize;
        let more = found.len() > offset + limit;
        let items = found
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(index, role)| state.view(index, cx, Some(role)))
            .collect();
        Ok(BoardPage {
            items,
            next_cursor: more.then(|| format!("o{}", offset + limit)),
        })
    }

    async fn get(&self, cx: &Ctx, key: &str) -> Result<BoardRecord, BoardsError> {
        let state = self.lock()?;
        let (index, role) = state.authorize(cx, key, BoardRole::Viewer)?;
        state.live(index)?;
        Ok(state.view(index, cx, Some(role)))
    }

    async fn create(&self, cx: &Ctx, input: CreateBoard) -> Result<BoardRecord, BoardsError> {
        if input.template.is_some() {
            // No item files here: nothing to build a board from.
            return Err(BoardsError::Unavailable);
        }
        let title = check_title(input.title.as_deref().unwrap_or("Untitled board"))?;
        let description = input.description.unwrap_or_default();
        check_description(&description)?;
        let org_role = input.org_role.unwrap_or(BoardRole::Editor);
        check_org_role(org_role)?;
        let mut state = self.lock()?;
        let index = state.insert(
            cx,
            NewBoard {
                title,
                description,
                visibility: input.visibility.unwrap_or(BoardVisibility::Org),
                org_role,
                source: None,
                members: Vec::new(),
                template: None,
            },
        );
        Ok(state.view(index, cx, Some(BoardRole::Owner)))
    }

    async fn update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: BoardPatch,
        expected: Option<Version>,
    ) -> Result<BoardRecord, BoardsError> {
        let title = patch.title.as_deref().map(check_title).transpose()?;
        if let Some(description) = patch.description.as_deref() {
            check_description(description)?;
        }
        if let Some(role) = patch.org_role {
            check_org_role(role)?;
        }
        let need = if patch.touches_sharing() {
            BoardRole::Owner
        } else {
            BoardRole::Editor
        };
        if patch.folder_id.is_some() {
            members_only(cx)?;
        }
        let mut state = self.lock()?;
        let (index, role) = state.authorize(cx, key, need)?;
        if let Some(Some(folder)) = patch.folder_id
            && state.folder_index(folder).is_err()
        {
            return Err(invalid(
                "/folder_id",
                "not_found",
                "There is no such folder.",
            ));
        }
        state.live(index)?;
        state.stale(index, expected)?;
        if state.boards[index].record.archived_at.is_some() {
            return Err(BoardsError::Conflict(
                "The board is archived; unarchive it first.".into(),
            ));
        }
        let before = state.boards[index].record.clone();
        let record = &mut state.boards[index].record;
        if let Some(t) = title {
            record.title = t;
        }
        if let Some(d) = patch.description {
            record.description = d;
        }
        if let Some(v) = patch.visibility {
            record.visibility = v;
        }
        if let Some(r) = patch.org_role {
            record.org_role = r;
        }
        if let Some(p) = patch.agent_policy {
            record.agent_policy = p;
        }
        if let Some(f) = patch.folder_id {
            record.folder_id = f;
        }
        let changed = (
            &record.title,
            &record.description,
            record.visibility,
            record.org_role,
            record.agent_policy,
            record.folder_id,
        ) != (
            &before.title,
            &before.description,
            before.visibility,
            before.org_role,
            before.agent_policy,
            before.folder_id,
        );
        if changed {
            state.touch(index, cx);
        }
        Ok(state.view(index, cx, Some(role)))
    }

    async fn members(&self, cx: &Ctx, key: &str) -> Result<Vec<BoardMember>, BoardsError> {
        let state = self.lock()?;
        let (index, _) = state.authorize(cx, key, BoardRole::Viewer)?;
        state.live(index)?;
        let mut members = state.boards[index].members.clone();
        members.sort_by_key(|m| (std::cmp::Reverse(m.role), m.created_at, m.principal));
        Ok(members)
    }

    async fn add_member(
        &self,
        cx: &Ctx,
        key: &str,
        input: AddBoardMember,
    ) -> Result<BoardMember, BoardsError> {
        let mut state = self.lock()?;
        let (index, _) = state.authorize(cx, key, BoardRole::Owner)?;
        state.live(index)?;
        let board = &state.boards[index];
        if input.principal == board.record.owner_id.as_uuid() {
            return Err(BoardsError::Conflict(
                "The owner already has full access.".into(),
            ));
        }
        if board.members.iter().any(|m| m.principal == input.principal) {
            return Err(BoardsError::Conflict(
                "The user is already a member of the board.".into(),
            ));
        }
        let member = BoardMember {
            principal: input.principal,
            role: input.role,
            created_at: cx.now(),
            created_by: cx.principal().user_id,
        };
        state.boards[index].members.push(member.clone());
        state.touch(index, cx);
        Ok(member)
    }

    async fn update_member(
        &self,
        cx: &Ctx,
        key: &str,
        principal: Uuid,
        patch: BoardMemberPatch,
    ) -> Result<BoardMember, BoardsError> {
        let mut state = self.lock()?;
        let (index, _) = state.authorize(cx, key, BoardRole::Owner)?;
        state.live(index)?;
        let position = state.boards[index]
            .members
            .iter()
            .position(|m| m.principal == principal)
            .ok_or(BoardsError::NotFound)?;
        if principal == state.boards[index].record.owner_id.as_uuid() {
            return Err(BoardsError::Conflict(
                "The owner's role cannot be changed.".into(),
            ));
        }
        if state.boards[index].members[position].role != patch.role {
            state.boards[index].members[position].role = patch.role;
            state.touch(index, cx);
        }
        Ok(state.boards[index].members[position].clone())
    }

    async fn remove_member(&self, cx: &Ctx, key: &str, principal: Uuid) -> Result<(), BoardsError> {
        let mut state = self.lock()?;
        // A member may leave on their own; anything else is the owner's call.
        let leaving = principal == me(cx);
        let (index, _) = state.authorize(
            cx,
            key,
            if leaving {
                BoardRole::Viewer
            } else {
                BoardRole::Owner
            },
        )?;
        state.live(index)?;
        let position = state.boards[index]
            .members
            .iter()
            .position(|m| m.principal == principal)
            .ok_or(BoardsError::NotFound)?;
        if principal == state.boards[index].record.owner_id.as_uuid() {
            return Err(BoardsError::Conflict("The owner cannot be removed.".into()));
        }
        state.boards[index].members.remove(position);
        state.touch(index, cx);
        Ok(())
    }

    async fn star(&self, cx: &Ctx, key: &str, starred: bool) -> Result<(), BoardsError> {
        let mut state = self.lock()?;
        let (index, _) = state.authorize(cx, key, BoardRole::Viewer)?;
        state.live(index)?;
        let user = me(cx);
        if starred {
            state.boards[index].starred_by.insert(user);
        } else {
            state.boards[index].starred_by.remove(&user);
        }
        Ok(())
    }

    async fn opened(&self, cx: &Ctx, key: &str) -> Result<(), BoardsError> {
        let mut state = self.lock()?;
        let (index, _) = state.authorize(cx, key, BoardRole::Viewer)?;
        state.live(index)?;
        let now = cx.now();
        state.boards[index].opened.insert(me(cx), now);
        Ok(())
    }

    async fn duplicate(
        &self,
        cx: &Ctx,
        key: &str,
        input: DuplicateBoard,
    ) -> Result<BoardRecord, BoardsError> {
        let wanted = input.title.as_deref().map(check_title).transpose()?;
        let mut state = self.lock()?;
        let (index, _) = state.authorize(cx, key, BoardRole::Viewer)?;
        state.live(index)?;
        let source = state.boards[index].clone();
        let r = &source.record;
        let title = wanted.unwrap_or_else(|| {
            format!("Copy of {}", r.title)
                .chars()
                .take(MAX_TITLE)
                .collect()
        });
        // A restricted source keeps its people, the old owner and co-owners as editors.
        let user = me(cx);
        let members = if r.visibility == BoardVisibility::Restricted {
            source
                .members
                .iter()
                .filter(|m| m.principal != user)
                .map(|m| BoardMember {
                    role: m.role.min(BoardRole::Editor),
                    ..m.clone()
                })
                .collect()
        } else {
            Vec::new()
        };
        let copy = state.insert(
            cx,
            NewBoard {
                title,
                description: r.description.clone(),
                visibility: r.visibility,
                org_role: r.org_role,
                source: Some(json!({"kind": "copy", "ref": r.key})),
                members,
                template: None,
            },
        );
        Ok(state.view(copy, cx, Some(BoardRole::Owner)))
    }

    async fn archive(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<BoardRecord, BoardsError> {
        let mut state = self.lock()?;
        let (index, role) = state.authorize(cx, key, BoardRole::Owner)?;
        state.live(index)?;
        state.stale(index, expected)?;
        if state.boards[index].record.archived_at.is_none() {
            state.boards[index].record.archived_at = Some(cx.now());
            state.touch(index, cx);
        }
        Ok(state.view(index, cx, Some(role)))
    }

    async fn unarchive(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<BoardRecord, BoardsError> {
        let mut state = self.lock()?;
        let (index, role) = state.authorize(cx, key, BoardRole::Owner)?;
        state.live(index)?;
        state.stale(index, expected)?;
        if state.boards[index].record.archived_at.is_some() {
            state.boards[index].record.archived_at = None;
            state.touch(index, cx);
        }
        Ok(state.view(index, cx, Some(role)))
    }

    async fn delete(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<(), BoardsError> {
        let mut state = self.lock()?;
        let (index, _) = state.authorize(cx, key, BoardRole::Owner)?;
        if state.boards[index].record.deleted_at.is_some() {
            return Ok(());
        }
        state.stale(index, expected)?;
        state.boards[index].record.deleted_at = Some(cx.now());
        state.touch(index, cx);
        Ok(())
    }

    async fn restore(&self, cx: &Ctx, key: &str) -> Result<BoardRecord, BoardsError> {
        let mut state = self.lock()?;
        let (index, role) = state.authorize(cx, key, BoardRole::Owner)?;
        let Some(deleted_at) = state.boards[index].record.deleted_at else {
            return Ok(state.view(index, cx, Some(role)));
        };
        let in_trash = cx.now().as_jiff().duration_since(deleted_at.as_jiff());
        if in_trash.as_secs() > 24 * 3600 * TRASH_DAYS {
            return Err(BoardsError::Conflict(
                "The board has been in the trash for more than 30 days.".into(),
            ));
        }
        let record = &mut state.boards[index].record;
        record.deleted_at = None;
        record.archived_at = None;
        state.touch(index, cx);
        Ok(state.view(index, cx, Some(role)))
    }

    async fn versions(&self, cx: &Ctx, key: &str) -> Result<Vec<BoardVersion>, BoardsError> {
        let state = self.lock()?;
        let (index, _) = state.authorize(cx, key, BoardRole::Viewer)?;
        state.live(index)?;
        let mut versions = state.boards[index].versions.clone();
        versions.reverse();
        Ok(versions)
    }

    async fn version(
        &self,
        cx: &Ctx,
        key: &str,
        version: Uuid,
    ) -> Result<BoardVersionDetail, BoardsError> {
        let state = self.lock()?;
        let (index, _) = state.authorize(cx, key, BoardRole::Viewer)?;
        state.live(index)?;
        let saved = state.boards[index]
            .versions
            .iter()
            .find(|v| v.id == version)
            .ok_or(BoardsError::NotFound)?;
        // No document: the fake keeps no items.
        Ok(BoardVersionDetail {
            version: saved.clone(),
            items: Vec::new(),
        })
    }

    async fn set_thumbnail(
        &self,
        cx: &Ctx,
        key: &str,
        file_id: Uuid,
    ) -> Result<BoardRecord, BoardsError> {
        let mut state = self.lock()?;
        let (index, role) = state.authorize(cx, key, BoardRole::Editor)?;
        state.live(index)?;
        if cx.principal().kind == wrapt_core::principal::PrincipalKind::Agent {
            return Err(BoardsError::Forbidden);
        }
        state.boards[index].record.thumbnail_file_id = Some(file_id);
        Ok(state.view(index, cx, Some(role)))
    }

    async fn create_version(
        &self,
        cx: &Ctx,
        key: &str,
        label: &str,
    ) -> Result<BoardVersion, BoardsError> {
        let label = label.trim();
        if label.is_empty() || label.chars().count() > 255 {
            return Err(invalid(
                "/label",
                "invalid",
                "The name is 1 to 255 characters.",
            ));
        }
        let mut state = self.lock()?;
        let (index, _) = state.authorize(cx, key, BoardRole::Editor)?;
        state.live(index)?;
        if state.boards[index].versions.len() >= MAX_VERSIONS {
            return Err(BoardsError::Conflict(
                "A board keeps at most 100 versions; delete one first.".into(),
            ));
        }
        state.next += 1;
        let version = BoardVersion {
            id: Uuid::from_u128(0x0190_0000_0000_7000_8000_1000_0000_0000 + u128::from(state.next)),
            kind: VersionKind::Manual,
            label: Some(label.to_owned()),
            doc_seq: 0,
            item_count: state.boards[index].record.item_count,
            created_at: cx.now(),
            created_by: cx.principal().user_id,
        };
        state.boards[index].versions.push(version.clone());
        Ok(version)
    }

    async fn delete_version(&self, cx: &Ctx, key: &str, version: Uuid) -> Result<(), BoardsError> {
        let mut state = self.lock()?;
        let (index, _) = state.authorize(cx, key, BoardRole::Editor)?;
        state.live(index)?;
        let versions = &mut state.boards[index].versions;
        let position = versions
            .iter()
            .position(|v| v.id == version)
            .ok_or(BoardsError::NotFound)?;
        versions.remove(position);
        Ok(())
    }

    async fn restore_version(
        &self,
        cx: &Ctx,
        key: &str,
        version: Uuid,
    ) -> Result<RestoreOutcome, BoardsError> {
        let state = self.lock()?;
        let (index, _) = state.authorize(cx, key, BoardRole::Editor)?;
        state.live(index)?;
        let board = &state.boards[index];
        if board.record.archived_at.is_some() {
            return Err(BoardsError::Conflict(
                "The board is archived; unarchive it first.".into(),
            ));
        }
        if !board.versions.iter().any(|v| v.id == version) {
            return Err(BoardsError::NotFound);
        }
        // No document: nothing differs.
        Ok(RestoreOutcome {
            version_id: version,
            restored: 0,
            changed: 0,
            removed: 0,
            doc_seq: None,
        })
    }

    async fn templates(&self, cx: &Ctx) -> Result<Vec<BoardTemplate>, BoardsError> {
        let state = self.lock()?;
        let mut out: Vec<BoardTemplate> = state
            .boards
            .iter()
            .filter_map(|board| {
                let role = effective_role(cx.principal(), board)?;
                let r = &board.record;
                (r.is_template && r.deleted_at.is_none() && r.archived_at.is_none()).then(|| {
                    BoardTemplate {
                        id: r.key.clone(),
                        kind: TemplateKind::Company,
                        title: r.title.clone(),
                        description: r.description.clone(),
                        category: r.template_category.clone().unwrap_or_default(),
                        item_count: r.item_count,
                        preview: None,
                        reference: Some(r.key.clone()),
                        thumbnail_file_id: None,
                        owner_id: Some(r.owner_id),
                        editable: role == BoardRole::Owner,
                        shape: TemplateShape::Board,
                    }
                })
            })
            .collect();
        out.sort_by(|a, b| {
            (a.category.to_lowercase(), a.title.to_lowercase())
                .cmp(&(b.category.to_lowercase(), b.title.to_lowercase()))
        });
        Ok(out)
    }

    async fn save_as_template(
        &self,
        cx: &Ctx,
        key: &str,
        input: SaveAsTemplate,
    ) -> Result<BoardRecord, BoardsError> {
        let title = input.title.as_deref().map(check_title).transpose()?;
        let category = match input.category.as_deref().map(str::trim) {
            None | Some("") => "Company".to_owned(),
            Some(c) if c.chars().count() > 64 => {
                return Err(invalid(
                    "/category",
                    "too_long",
                    "The category must be at most 64 characters.",
                ));
            }
            Some(c) => c.to_owned(),
        };
        if let Some(d) = input.description.as_deref() {
            check_description(d)?;
        }
        let mut state = self.lock()?;
        let (index, _) = state.authorize(cx, key, BoardRole::Owner)?;
        state.live(index)?;
        let source = state.boards[index].record.clone();
        let copy = state.insert(
            cx,
            NewBoard {
                title: title.unwrap_or_else(|| source.title.clone()),
                description: input
                    .description
                    .unwrap_or_else(|| source.description.clone()),
                visibility: BoardVisibility::Org,
                org_role: BoardRole::Viewer,
                source: Some(json!({"kind": "copy", "ref": source.key})),
                members: Vec::new(),
                template: Some(category),
            },
        );
        Ok(state.view(copy, cx, Some(BoardRole::Owner)))
    }

    async fn frame_templates(&self, cx: &Ctx) -> Result<Vec<BoardTemplate>, BoardsError> {
        // No documents: the fake holds no frame templates.
        members_only(cx)?;
        Ok(Vec::new())
    }

    async fn save_frame_as_template(
        &self,
        cx: &Ctx,
        key: &str,
        input: SaveFrameAsTemplate,
    ) -> Result<BoardRecord, BoardsError> {
        if let Some(t) = input.title.as_deref() {
            check_title(t)?;
        }
        if let Some(d) = input.description.as_deref() {
            check_description(d)?;
        }
        let state = self.lock()?;
        let (index, _) = state.authorize(cx, key, BoardRole::Owner)?;
        state.live(index)?;
        // No document: the fake keeps no items, so there is no such frame.
        Err(BoardsError::NotFound)
    }

    async fn template_items(&self, cx: &Ctx, key: &str) -> Result<BoardJson, BoardsError> {
        let state = self.lock()?;
        let (index, _) = state.authorize(cx, key, BoardRole::Viewer)?;
        let r = &state.boards[index].record;
        if !r.is_template || r.deleted_at.is_some() || r.archived_at.is_some() {
            return Err(BoardsError::NotFound);
        }
        Ok(BoardJson::new(Vec::new()))
    }

    async fn folders(
        &self,
        cx: &Ctx,
        _project: Option<&str>,
    ) -> Result<Vec<BoardFolder>, BoardsError> {
        members_only(cx)?;
        let state = self.lock()?;
        let mut out: Vec<BoardFolder> = (0..state.folders.len())
            .map(|i| state.folder_view(i, cx))
            .collect();
        out.sort_by_key(|a| (a.name.to_lowercase(), a.id));
        Ok(out)
    }

    async fn create_folder(
        &self,
        cx: &Ctx,
        input: CreateBoardFolder,
    ) -> Result<BoardFolder, BoardsError> {
        members_only(cx)?;
        let name = check_folder_name(&input.name)?;
        let mut state = self.lock()?;
        if state.name_taken(&name, None) {
            return Err(invalid(
                "/name",
                "duplicate",
                "A folder with this name exists.",
            ));
        }
        if state.folders.len() >= MAX_FOLDERS {
            return Err(BoardsError::Conflict(
                "A workspace holds at most 200 folders; delete one first.".into(),
            ));
        }
        state.next += 1;
        let now = cx.now();
        let number = state.next;
        state.folders.push(StoredFolder {
            id: Uuid::from_u128(0x0190_0000_0000_7000_8000_2000_0000_0000 + u128::from(number)),
            name,
            version: Version::INITIAL,
            created_at: now,
            updated_at: now,
        });
        Ok(state.folder_view(state.folders.len() - 1, cx))
    }

    async fn rename_folder(
        &self,
        cx: &Ctx,
        id: Uuid,
        patch: BoardFolderPatch,
        expected: Option<Version>,
    ) -> Result<BoardFolder, BoardsError> {
        members_only(cx)?;
        let name = check_folder_name(&patch.name)?;
        let mut state = self.lock()?;
        let index = state.folder_index(id)?;
        if expected.is_some_and(|e| e != state.folders[index].version) {
            return Err(BoardsError::VersionConflict {
                current: state.folders[index].version,
            });
        }
        if state.name_taken(&name, Some(id)) {
            return Err(invalid(
                "/name",
                "duplicate",
                "A folder with this name exists.",
            ));
        }
        if state.folders[index].name != name {
            let folder = &mut state.folders[index];
            folder.name = name;
            folder.version = folder.version.next().unwrap_or(folder.version);
            folder.updated_at = cx.now();
        }
        Ok(state.folder_view(index, cx))
    }

    async fn delete_folder(
        &self,
        cx: &Ctx,
        id: Uuid,
        expected: Option<Version>,
    ) -> Result<(), BoardsError> {
        members_only(cx)?;
        let mut state = self.lock()?;
        let index = state.folder_index(id)?;
        if expected.is_some_and(|e| e != state.folders[index].version) {
            return Err(BoardsError::VersionConflict {
                current: state.folders[index].version,
            });
        }
        for i in 0..state.boards.len() {
            if state.boards[i].record.folder_id == Some(id) {
                state.boards[i].record.folder_id = None;
                state.touch(i, cx);
            }
        }
        state.folders.remove(index);
        Ok(())
    }

    async fn shortcuts(&self, cx: &Ctx) -> Result<BoardShortcuts, BoardsError> {
        let state = self.lock()?;
        Ok(state.shortcuts.get(&me(cx)).cloned().unwrap_or_default())
    }

    async fn replace_shortcuts(
        &self,
        cx: &Ctx,
        input: BoardShortcuts,
    ) -> Result<BoardShortcuts, BoardsError> {
        if cx.principal().kind == PrincipalKind::Agent {
            return Err(BoardsError::Forbidden);
        }
        check_shortcuts(&input).map_err(BoardsError::Invalid)?;
        let mut state = self.lock()?;
        if input.bindings.is_empty() {
            state.shortcuts.remove(&me(cx));
        } else {
            state.shortcuts.insert(me(cx), input.clone());
        }
        Ok(input)
    }

    async fn viewer_history(
        &self,
        cx: &Ctx,
        key: &str,
        range: ViewerRange,
    ) -> Result<ViewerHistory, BoardsError> {
        let state = self.lock()?;
        let (index, _) = state.authorize(cx, key, BoardRole::Viewer)?;
        state.live(index)?;
        Ok(ViewerHistory {
            range,
            step_seconds: range.step_seconds(),
            items: Vec::new(),
        })
    }
}
