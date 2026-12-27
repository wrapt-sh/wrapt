//! The Boards service: authorization, locking and the event writes happen here; HTTP handlers
//! call it and nothing else. The board operations live in `boards`, the members in `sharing`,
//! the versions in `versions`.

use std::fmt::Display;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_authz::{
    Action, AuthzError, Decision, Resource, WriteDecision, agent_write_policy, decide,
};
use wrapt_boards_api::{
    AddBoardMember, AgentPolicy, BoardFolder, BoardFolderPatch, BoardJson, BoardMember,
    BoardMemberPatch, BoardPage, BoardPatch, BoardRecord, BoardRole, BoardShortcuts, BoardTemplate,
    BoardVersion, BoardVersionDetail, BoardsError, BoardsService, CreateBoard, CreateBoardFolder,
    DuplicateBoard, ListBoards, MODULE, RestoreOutcome, SaveAsTemplate, SaveFrameAsTemplate,
    TemplateShape,
};
use wrapt_core::actor::ActorKind;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind};
use wrapt_core::{Ctx, Version};
use wrapt_db::{DbError, Tx};

use crate::repo::{self, BoardRow, Stamp, Which};
use crate::roles::{Access, Need, allows, effective_role};
use crate::{BoardsDeps, ENABLED, SCHEMA};

/// Logs `error` (never board content) and answers `Unavailable`.
pub(crate) fn unavailable(error: impl Display) -> Failure {
    tracing::error!(error = %error, "boards store error");
    Failure::Error(BoardsError::Unavailable)
}

pub(crate) fn denied(error: AuthzError) -> BoardsError {
    match error {
        AuthzError::NotFound => BoardsError::NotFound,
        AuthzError::Forbidden(_) | AuthzError::StepUpRequired => BoardsError::Forbidden,
        AuthzError::InvalidIdentifier => {
            tracing::error!(error = %error, "boards authorization error");
            BoardsError::Unavailable
        }
    }
}

/// Why a write failed. A stale version carries the board as it is now (read from the locked
/// row, so the caller may see it) for the `412` body.
#[derive(Debug)]
pub(crate) enum Failure {
    Error(BoardsError),
    /// The plugin purge's fence is set (`fence`): nothing is written. Answers `Unavailable`; a
    /// job ends without writing.
    Fenced,
    Stale {
        expected: Version,
        current: Box<BoardRecord>,
    },
}

impl From<BoardsError> for Failure {
    fn from(error: BoardsError) -> Self {
        Self::Error(error)
    }
}

impl From<DbError> for Failure {
    fn from(error: DbError) -> Self {
        match error {
            DbError::Conflict { .. } => Self::Error(BoardsError::Conflict(
                "The board changed concurrently; retry the operation.".into(),
            )),
            other => unavailable(other),
        }
    }
}

impl From<sqlx::Error> for Failure {
    fn from(error: sqlx::Error) -> Self {
        DbError::from(error).into()
    }
}

impl From<wrapt_events::EventsError> for Failure {
    fn from(error: wrapt_events::EventsError) -> Self {
        match error {
            wrapt_events::EventsError::Db(e) => e.into(),
            other => unavailable(other),
        }
    }
}

impl From<wrapt_graph::GraphError> for Failure {
    fn from(error: wrapt_graph::GraphError) -> Self {
        match error {
            wrapt_graph::GraphError::Db(e) => e.into(),
            wrapt_graph::GraphError::Events(e) => e.into(),
            other => unavailable(other),
        }
    }
}

impl From<crate::docs::DocsError> for Failure {
    fn from(error: crate::docs::DocsError) -> Self {
        match error {
            crate::docs::DocsError::Unavailable => Self::Error(BoardsError::Unavailable),
            crate::docs::DocsError::Invalid(detail) => unavailable(detail),
            crate::docs::DocsError::Denied => Self::Error(BoardsError::Forbidden),
            crate::docs::DocsError::Agent(error) => Self::Error(error),
            crate::docs::DocsError::Fenced => Self::Error(BoardsError::Conflict(
                "a later attempt of this proposal fenced this one".to_owned(),
            )),
            crate::docs::DocsError::RevertConflict(_) => Self::Error(BoardsError::Conflict(
                "the board changed since the change that is being undone".to_owned(),
            )),
            crate::docs::DocsError::Limit(message) => {
                Self::Error(BoardsError::Invalid(vec![wrapt_core::FieldError::new(
                    "/items", "limit", message,
                )]))
            }
        }
    }
}

impl From<Failure> for BoardsError {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Error(e) => e,
            Failure::Fenced => BoardsError::Unavailable,
            Failure::Stale { current, .. } => BoardsError::VersionConflict {
                current: current.version,
            },
        }
    }
}

/// The Boards service over the platform handles.
#[derive(Clone)]
pub(crate) struct Service {
    pub(crate) deps: BoardsDeps,
    /// Privacy maintenance (C15 erasure, retention expiry): its write transactions are exempt
    /// from the purge fence (`fence::exempt`), so personal data stays erasable and expirable
    /// while a failed purge leaves the plugin in maintenance.
    maintenance: bool,
}

/// A board the caller may act on, with the caller's effective role.
pub(crate) struct Loaded {
    pub(crate) row: BoardRow,
    pub(crate) role: BoardRole,
}

/// Whether the caller is an agent (principal or actor).
pub(crate) fn is_agent(cx: &Ctx) -> bool {
    cx.principal().kind == PrincipalKind::Agent
        || cx.principal().plugin_id.is_some()
        || cx.actor().kind() == ActorKind::Agent
}

/// Who is writing, and when.
pub(crate) fn stamp(cx: &Ctx) -> Result<Stamp, Failure> {
    Ok(Stamp {
        at: cx.now(),
        by: cx.actor().user_id().as_uuid(),
        via: serde_json::to_value(cx.actor()).map_err(unavailable)?,
    })
}

/// The ceiling for module-level calls without a board (list, create): scopes, the guest rule.
pub(crate) fn require_module(principal: &Principal, action: Action) -> Result<(), BoardsError> {
    let resource = Resource {
        id: Uuid::nil(),
        module: MODULE,
        visibility: wrapt_authz::Visibility::Org,
        acl_principals: &[],
        data_class: None,
    };
    match decide(principal, action, &resource) {
        Decision::Allow => Ok(()),
        Decision::NotFound => Err(BoardsError::NotFound),
        Decision::Forbidden(_) => Err(BoardsError::Forbidden),
    }
}

/// The answer of [`Service::archived_hint`]: whether `project` was archived.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ArchivedHint {
    project: Option<Uuid>,
    archived: bool,
}

/// The actions an archived project refuses (ADR-0112, PRJ-FR-02); reading is unaffected.
const fn limited_by_archive(action: Action) -> bool {
    matches!(
        action,
        Action::Write | Action::Comment | Action::Delete | Action::Share
    )
}

impl Service {
    pub(crate) fn new(deps: BoardsDeps) -> Self {
        Self {
            deps,
            maintenance: false,
        }
    }

    /// The same service for privacy maintenance: its write transactions are exempt from the
    /// purge fence.
    pub(crate) fn maintenance(deps: BoardsDeps) -> Self {
        Self {
            deps,
            maintenance: true,
        }
    }

    /// A transaction for a WRITE operation: the purge fence is read `FOR SHARE` in it (a purge
    /// that sets the fence waits for this transaction) and `Unavailable` answers while it is set.
    /// Privacy maintenance sets the exemption instead. Reads use [`begin`](Self::begin).
    pub(crate) async fn begin_write(&self, cx: &Ctx) -> Result<Tx, Failure> {
        let mut tx = self.begin(cx).await?;
        if self.maintenance {
            crate::fence::exempt(&mut tx).await?;
        } else {
            crate::fence::ensure_open(&mut tx).await?;
        }
        Ok(tx)
    }

    pub(crate) async fn begin(&self, cx: &Ctx) -> Result<Tx, Failure> {
        Tx::begin(&self.deps.db, SCHEMA, cx)
            .await
            .map_err(unavailable)
    }

    /// The kill switch: `503` while `boards.enabled` is off for the caller.
    pub(crate) fn enabled(&self, cx: &Ctx) -> Result<(), BoardsError> {
        if self.deps.settings.is_on(&ENABLED, cx.principal()) {
            Ok(())
        } else {
            Err(BoardsError::Disabled)
        }
    }

    /// Reads the board (locking it when `lock`) and decides `action` for the caller: the ceiling
    /// of ADR-0009 first (visibility, scopes, the agent ceiling, the guest rule), then the board
    /// role against `need`. A board the caller cannot see is `NotFound`; one they see but may
    /// not do this to is `Forbidden`. A trashed board is returned like any other: the caller
    /// decides what trash means for its operation.
    pub(crate) async fn authorize(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        action: Action,
        need: Need,
        lock: bool,
    ) -> Result<Loaded, Failure> {
        self.authorize_known(tx, cx, which, action, need, lock, None)
            .await
    }

    /// Whether the board's project is archived, asked while no transaction is held: the registry
    /// lookup takes a connection of its own, and a request that asks the pool for a second one
    /// while it holds one can wait on others doing the same until the checkout times out. Pass
    /// the answer to [`authorize_known`](Self::authorize_known). `None` when there is nothing to
    /// know (a read, which the archive does not limit; no such board; the system; a registry
    /// that cannot answer): `authorize_known` then asks inside the transaction and answers as
    /// it always did.
    ///
    /// The answer is about the project the board was in when it was asked. If the board is
    /// moved to another project before the request's transaction reads it, `authorize_known`
    /// sees the two differ and asks again, so a hint never answers for the wrong project. A
    /// project archived in the moments between the question and the write is the same race a
    /// request that arrived a moment earlier would have had.
    pub(crate) async fn archived_hint(
        &self,
        cx: &Ctx,
        which: Which,
        action: Action,
    ) -> Option<ArchivedHint> {
        if cx.principal().is_system() || !limited_by_archive(action) {
            return None;
        }
        let mut tx = self.begin(cx).await.ok()?;
        let row = repo::find(&mut tx, which, false).await.ok()?;
        let _ = tx.rollback().await;
        let project = row?.project_id;
        let archived = crate::scope::archived_among(self.deps.directory.as_ref(), &[project])
            .await
            .ok()?;
        Some(ArchivedHint {
            project,
            archived: !archived.is_empty(),
        })
    }

    /// As [`authorize`](Self::authorize), with the archived-project answer of
    /// [`archived_hint`](Self::archived_hint) when the caller asked before its transaction.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn authorize_known(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        action: Action,
        need: Need,
        lock: bool,
        archived: Option<ArchivedHint>,
    ) -> Result<Loaded, Failure> {
        let principal = cx.principal();
        let row = repo::find(tx, which, lock)
            .await?
            .ok_or(BoardsError::NotFound)?;
        // The project (ADR-0112): a board of a project the caller does not reach, or where Boards
        // is off, does not exist for them. Before anything else is judged.
        if !crate::scope::reaches(principal, row.project_id) {
            return Err(BoardsError::NotFound.into());
        }
        let members = repo::rows_for(tx, &[row.id], &principal.principal_ids).await?;
        let rows: Vec<(Uuid, BoardRole)> = members.iter().map(|(_, p, r)| (*p, *r)).collect();
        let data_class = row
            .data_class
            .as_deref()
            .and_then(|c| c.parse::<wrapt_core::principal::DataClass>().ok());
        let resource = Resource {
            id: row.id,
            module: MODULE,
            visibility: row.authz_visibility(),
            acl_principals: &row.acl_principals,
            data_class,
        };
        match decide(principal, action, &resource) {
            Decision::Allow => {}
            Decision::NotFound => return Err(BoardsError::NotFound.into()),
            Decision::Forbidden(_) => return Err(BoardsError::Forbidden.into()),
        }
        // A class this process does not know hides the board from everyone but the system.
        if row.data_class.is_some() && data_class.is_none() && !principal.is_system() {
            return Err(BoardsError::NotFound.into());
        }
        let role = effective_role(
            principal,
            &Access {
                owner: row.owner_id,
                visibility: row.authz_visibility(),
                org_role: row.org_role,
                members: &rows,
            },
        )
        .ok_or(BoardsError::NotFound)?;
        // The trash is the owner's: anyone else no longer finds the board.
        if row.deleted_at.is_some() && role < BoardRole::Owner {
            return Err(BoardsError::NotFound.into());
        }
        if !allows(Some(role), need) {
            return Err(BoardsError::Forbidden.into());
        }
        // An archived project is read-only (ADR-0112, PRJ-FR-02): the board no longer changes,
        // is not shared, commented on or trashed; reading it is unaffected.
        if !principal.is_system()
            && limited_by_archive(action)
            && match archived {
                Some(known) if known.project == row.project_id => known.archived,
                _ => !crate::scope::archived_among(self.deps.directory.as_ref(), &[row.project_id])
                    .await
                    .map_err(|e| Failure::from(crate::scope::from_projects_error(e)))?
                    .is_empty(),
            }
        {
            return Err(BoardsError::ProjectArchived.into());
        }
        // A company template is edited and removed by its owner and admins only, whatever
        // member rows it has (BRD-FR-62).
        if row.is_template && need == Need::Write && role < BoardRole::Owner {
            return Err(BoardsError::Forbidden.into());
        }
        Ok(Loaded { row, role })
    }

    /// What an agent's write may do to this board (ADR-0034 policy, ADR-0012 write policies):
    /// REST writes never wait for review, so a held write is refused with the rule's name.
    pub(crate) fn agent_write(&self, cx: &Ctx, policy: AgentPolicy) -> Result<(), BoardsError> {
        if !is_agent(cx) {
            return Ok(());
        }
        match policy {
            AgentPolicy::Direct => {}
            AgentPolicy::Review => {
                return Err(BoardsError::Denied(
                    "This board holds agents' changes for review.".to_owned(),
                ));
            }
            AgentPolicy::ReadOnly => {
                return Err(BoardsError::Denied(
                    "This board is read-only for agents.".to_owned(),
                ));
            }
        }
        self.agent_grant_write(cx)
    }

    /// The agent's own write policy for `boards:write`.
    pub(crate) fn agent_grant_write(&self, cx: &Ctx) -> Result<(), BoardsError> {
        if is_agent(cx) {
            let scope = "boards:write".parse().map_err(|e| {
                tracing::error!(error = ?e, "the boards:write scope does not parse");
                BoardsError::Unavailable
            })?;
            if agent_write_policy(cx.principal(), scope) != WriteDecision::Apply {
                return Err(BoardsError::Denied(
                    "The agent's write policy holds this change for review.".to_owned(),
                ));
            }
        }
        Ok(())
    }
}

/// The user id of the caller as a plain uuid.
pub(crate) fn me(cx: &Ctx) -> Uuid {
    cx.principal().user_id.as_uuid()
}

pub(crate) fn user(id: Uuid) -> UserId {
    UserId::from_uuid(id)
}

#[async_trait]
impl BoardsService for Service {
    async fn list(&self, cx: &Ctx, query: ListBoards) -> Result<BoardPage, BoardsError> {
        Ok(self.board_list(cx, query).await?)
    }

    async fn get(&self, cx: &Ctx, key: &str) -> Result<BoardRecord, BoardsError> {
        Ok(self.board_get(cx, key).await?)
    }

    async fn create(&self, cx: &Ctx, input: CreateBoard) -> Result<BoardRecord, BoardsError> {
        Ok(self.board_create(cx, input, None).await?)
    }

    async fn update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: BoardPatch,
        expected: Option<Version>,
    ) -> Result<BoardRecord, BoardsError> {
        Ok(self.board_update(cx, key, patch, expected, None).await?)
    }

    async fn members(&self, cx: &Ctx, key: &str) -> Result<Vec<BoardMember>, BoardsError> {
        Ok(self.members_list(cx, key).await?)
    }

    async fn add_member(
        &self,
        cx: &Ctx,
        key: &str,
        input: AddBoardMember,
    ) -> Result<BoardMember, BoardsError> {
        Ok(self.member_add(cx, key, input, None).await?)
    }

    async fn update_member(
        &self,
        cx: &Ctx,
        key: &str,
        principal: Uuid,
        patch: BoardMemberPatch,
    ) -> Result<BoardMember, BoardsError> {
        Ok(self.member_update(cx, key, principal, patch, None).await?)
    }

    async fn remove_member(&self, cx: &Ctx, key: &str, principal: Uuid) -> Result<(), BoardsError> {
        Ok(self.member_remove(cx, key, principal, None).await?)
    }

    async fn star(&self, cx: &Ctx, key: &str, starred: bool) -> Result<(), BoardsError> {
        Ok(self.board_star(cx, key, starred).await?)
    }

    async fn opened(&self, cx: &Ctx, key: &str) -> Result<(), BoardsError> {
        Ok(self.board_opened(cx, key).await?)
    }

    async fn duplicate(
        &self,
        cx: &Ctx,
        key: &str,
        input: DuplicateBoard,
    ) -> Result<BoardRecord, BoardsError> {
        Ok(self.board_duplicate(cx, key, input, None).await?)
    }

    async fn archive(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<BoardRecord, BoardsError> {
        Ok(self.board_archive(cx, key, expected, None).await?)
    }

    async fn unarchive(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<BoardRecord, BoardsError> {
        Ok(self.board_unarchive(cx, key, expected, None).await?)
    }

    async fn delete(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<(), BoardsError> {
        Ok(self.board_delete(cx, key, expected, None).await?)
    }

    async fn restore(&self, cx: &Ctx, key: &str) -> Result<BoardRecord, BoardsError> {
        Ok(self.board_restore(cx, key, None).await?)
    }

    async fn versions(&self, cx: &Ctx, key: &str) -> Result<Vec<BoardVersion>, BoardsError> {
        Ok(self.versions_list(cx, key).await?)
    }

    async fn version(
        &self,
        cx: &Ctx,
        key: &str,
        version: Uuid,
    ) -> Result<BoardVersionDetail, BoardsError> {
        Ok(self.version_detail(cx, key, version).await?)
    }

    async fn set_thumbnail(
        &self,
        cx: &Ctx,
        key: &str,
        file_id: Uuid,
    ) -> Result<BoardRecord, BoardsError> {
        Ok(self.thumbnail_set(cx, key, file_id).await?)
    }

    async fn create_version(
        &self,
        cx: &Ctx,
        key: &str,
        label: &str,
    ) -> Result<BoardVersion, BoardsError> {
        Ok(self.version_create(cx, key, label).await?)
    }

    async fn delete_version(&self, cx: &Ctx, key: &str, version: Uuid) -> Result<(), BoardsError> {
        Ok(self.version_delete(cx, key, version).await?)
    }

    async fn restore_version(
        &self,
        cx: &Ctx,
        key: &str,
        version: Uuid,
    ) -> Result<RestoreOutcome, BoardsError> {
        Ok(self.version_restore(cx, key, version).await?)
    }

    async fn templates(&self, cx: &Ctx) -> Result<Vec<BoardTemplate>, BoardsError> {
        Ok(self.templates_list(cx).await?)
    }

    async fn save_as_template(
        &self,
        cx: &Ctx,
        key: &str,
        input: SaveAsTemplate,
    ) -> Result<BoardRecord, BoardsError> {
        Ok(self.save_template(cx, key, input, None).await?)
    }

    async fn frame_templates(&self, cx: &Ctx) -> Result<Vec<BoardTemplate>, BoardsError> {
        Ok(self.templates_of(cx, TemplateShape::Frame).await?)
    }

    async fn save_frame_as_template(
        &self,
        cx: &Ctx,
        key: &str,
        input: SaveFrameAsTemplate,
    ) -> Result<BoardRecord, BoardsError> {
        Ok(self.save_frame_template(cx, key, input, None).await?)
    }

    async fn template_items(&self, cx: &Ctx, key: &str) -> Result<BoardJson, BoardsError> {
        Ok(self.template_content(cx, key).await?)
    }

    async fn folders(
        &self,
        cx: &Ctx,
        project: Option<&str>,
    ) -> Result<Vec<BoardFolder>, BoardsError> {
        Ok(self.folder_list(cx, project).await?)
    }

    async fn create_folder(
        &self,
        cx: &Ctx,
        input: CreateBoardFolder,
    ) -> Result<BoardFolder, BoardsError> {
        Ok(self.folder_create(cx, input).await?)
    }

    async fn rename_folder(
        &self,
        cx: &Ctx,
        id: Uuid,
        patch: BoardFolderPatch,
        expected: Option<Version>,
    ) -> Result<BoardFolder, BoardsError> {
        Ok(self.folder_rename(cx, id, patch, expected).await?)
    }

    async fn delete_folder(
        &self,
        cx: &Ctx,
        id: Uuid,
        expected: Option<Version>,
    ) -> Result<(), BoardsError> {
        Ok(self.folder_delete(cx, id, expected).await?)
    }

    async fn shortcuts(&self, cx: &Ctx) -> Result<BoardShortcuts, BoardsError> {
        Ok(self.shortcuts_get(cx).await?)
    }

    async fn replace_shortcuts(
        &self,
        cx: &Ctx,
        input: BoardShortcuts,
    ) -> Result<BoardShortcuts, BoardsError> {
        Ok(self.shortcuts_replace(cx, input).await?)
    }

    async fn viewer_history(
        &self,
        cx: &Ctx,
        key: &str,
        range: wrapt_boards_api::ViewerRange,
    ) -> Result<wrapt_boards_api::ViewerHistory, BoardsError> {
        Ok(self.viewers_history(cx, key, range).await?)
    }
}
