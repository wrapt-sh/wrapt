//! The Notes service: authorization, locking and the event writes happen here; HTTP handlers
//! call it and nothing else. The space and member methods live in `spaces`; the page, content
//! and edit methods are `Unavailable` stubs that Groups D to H replace.

use std::fmt::Display;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_authz::{Action, AuthzError, Resource, Visibility, require};
use wrapt_core::actor::ActorKind;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind};
use wrapt_core::{Ctx, Version};
use wrapt_db::{DbError, Transient, Tx};
use wrapt_notes_api::{
    AddMember, AgentEditRecord, AttachNote, ChangedSince, ContentFormat, ContentRead,
    ContentRequest, CreateNote, CreateSpace, EditOutcome, EditRequest, MODULE, MemberPatch,
    MoveNote, Note, NoteChange, NoteContent, NoteExport, NotePatch, NotesError, NotesService,
    RevertOutcome, Space, SpaceId, SpaceMember, SpacePatch, TrashedNote, TreeNode,
};

use crate::collab::DocOps;
use crate::repo::Stamp;
use crate::{ENABLED, NotesDeps, SCHEMA};

/// Logs `error` (never page content) and answers `Unavailable`.
pub(crate) fn unavailable(error: impl Display) -> NotesError {
    tracing::error!(error = %error, "notes store error");
    NotesError::Unavailable
}

pub(crate) fn denied(error: AuthzError) -> NotesError {
    match error {
        AuthzError::NotFound => NotesError::NotFound,
        AuthzError::Forbidden(_) | AuthzError::StepUpRequired => NotesError::Forbidden,
        AuthzError::InvalidIdentifier => unavailable(error),
    }
}

/// Why a write failed. A stale version carries the entity as it is now (read from the locked
/// row, so the caller may see it) for the `412` body. Database failures stay classified until
/// `retry_tx` has seen them (a deadlock or serialization failure runs the transaction again).
#[derive(Debug)]
pub(crate) enum Failure {
    Error(NotesError),
    Stale {
        expected: Version,
        current: Box<Space>,
    },
    StaleNote {
        expected: Version,
        current: Box<Note>,
        resources: Vec<Uuid>,
    },
    Db(DbError),
    /// The state read before the tree lock changed; run the transaction again.
    Restart,
}

impl From<NotesError> for Failure {
    fn from(error: NotesError) -> Self {
        Self::Error(error)
    }
}

impl From<DbError> for Failure {
    fn from(error: DbError) -> Self {
        Self::Db(error)
    }
}

impl From<sqlx::Error> for Failure {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(DbError::from(error))
    }
}

impl From<wrapt_events::EventsError> for Failure {
    fn from(error: wrapt_events::EventsError) -> Self {
        match error {
            wrapt_events::EventsError::Db(e) => Self::Db(e),
            other => Self::Error(unavailable(other)),
        }
    }
}

impl From<wrapt_graph::GraphError> for Failure {
    fn from(error: wrapt_graph::GraphError) -> Self {
        match error {
            wrapt_graph::GraphError::Db(e) => Self::Db(e),
            wrapt_graph::GraphError::Events(e) => e.into(),
            other => Self::Error(unavailable(other)),
        }
    }
}

impl Transient for Failure {
    fn transient_sqlstate(&self) -> Option<&str> {
        match self {
            Self::Db(e) => e.transient_sqlstate(),
            Self::Restart => Some("40001"),
            _ => None,
        }
    }
}

impl From<Failure> for NotesError {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Error(e) => e,
            Failure::Stale { current, .. } => NotesError::VersionConflict {
                current: current.version,
            },
            Failure::StaleNote { current, .. } => NotesError::VersionConflict {
                current: current.version,
            },
            Failure::Db(DbError::Conflict { .. }) | Failure::Restart => {
                NotesError::Conflict("The page changed concurrently; retry the operation.".into())
            }
            Failure::Db(e) => unavailable(e),
        }
    }
}

/// The Notes service over the platform handles.
#[derive(Clone)]
pub(crate) struct Service {
    pub(crate) deps: NotesDeps,
    /// Server operations on live documents (`render_live` for `min_version` reads).
    pub(crate) ops: DocOps,
    /// Proposal author for row attribution; authorization and transaction actor stay the reviewer's.
    pub(crate) author: Option<wrapt_core::Actor>,
}

/// Requires `action` on the module's collection: scopes (`notes:read|write`), the guest rule,
/// the agent ceiling and data classes, with the space treated as an organisation-visible
/// resource. The space's own visibility (kind, member rows) is checked from the rows read in the
/// same statement.
pub(crate) fn require_module(
    principal: &Principal,
    action: Action,
    id: Uuid,
) -> Result<(), NotesError> {
    require(
        principal,
        action,
        &Resource {
            id,
            module: MODULE,
            visibility: Visibility::Org,
            acl_principals: &[],
            data_class: None,
        },
    )
    .map_err(denied)
}

/// Whether the caller is an agent (principal or actor).
pub(crate) fn is_agent(cx: &Ctx) -> bool {
    cx.principal().kind == PrincipalKind::Agent
        || cx.principal().plugin_id.is_some()
        || cx.actor().kind() == ActorKind::Agent
}

/// Who is writing, and when.
pub(crate) fn stamp(cx: &Ctx) -> Result<Stamp, NotesError> {
    Ok(Stamp {
        at: cx.now(),
        by: cx.actor().user_id().as_uuid(),
        via: serde_json::to_value(cx.actor()).map_err(unavailable)?,
    })
}

impl Service {
    /// REST writes have no proposal response; tools gate held writes before calling them.
    pub(crate) fn direct_agent_write(
        &self,
        cx: &Ctx,
        floor: wrapt_notes_api::AgentPolicy,
    ) -> Result<(), NotesError> {
        if is_agent(cx)
            && (floor != wrapt_notes_api::AgentPolicy::Direct
                || wrapt_authz::agent_write_policy(
                    cx.principal(),
                    "notes:write".parse().map_err(unavailable)?,
                ) != wrapt_authz::WriteDecision::Apply)
        {
            return Err(NotesError::NotForAgents);
        }
        Ok(())
    }
    /// A service whose server operations go through the `doc_request` queue (a process without a
    /// collaboration runtime: workers, tests).
    pub(crate) fn new(deps: NotesDeps) -> Self {
        let ops = DocOps::queue_only(
            deps.db.clone(),
            Arc::clone(&deps.clock),
            Duration::from_secs(10),
        );
        Self {
            deps,
            ops,
            author: None,
        }
    }

    /// A service whose server operations run in the local leader when this process leads.
    pub(crate) fn with_ops(deps: NotesDeps, ops: DocOps) -> Self {
        Self {
            deps,
            ops,
            author: None,
        }
    }

    pub(crate) fn approved(&self, author: wrapt_core::Actor) -> Self {
        Self {
            author: Some(author),
            ..self.clone()
        }
    }

    pub(crate) fn stamp(&self, cx: &Ctx) -> Result<Stamp, NotesError> {
        match &self.author {
            Some(author) => Ok(Stamp {
                at: cx.now(),
                by: author.user_id().as_uuid(),
                via: serde_json::to_value(author).map_err(unavailable)?,
            }),
            None => stamp(cx),
        }
    }

    pub(crate) async fn begin(&self, cx: &Ctx) -> Result<Tx, NotesError> {
        Tx::begin(&self.deps.db, SCHEMA, cx)
            .await
            .map_err(unavailable)
    }

    /// The kill switch (plan D22): `503` while `notes.enabled` is off for the caller.
    pub(crate) fn enabled(&self, cx: &Ctx) -> Result<(), NotesError> {
        if self.deps.settings.is_on(&ENABLED, cx.principal()) {
            Ok(())
        } else {
            Err(NotesError::Disabled)
        }
    }

    /// The preamble of every mutation that agents may not make yet (plan D3): the kill switch,
    /// then the agent refusal.
    pub(crate) fn begin_mutation(&self, cx: &Ctx) -> Result<(), NotesError> {
        self.enabled(cx)?;
        if is_agent(cx) {
            return Err(NotesError::NotForAgents);
        }
        Ok(())
    }

    /// Drops the in-process cached principal of `user` after a membership change; other
    /// processes catch up within identity's 30 s cache (plan D3).
    pub(crate) fn evict(&self, user: Uuid) {
        self.deps
            .identity
            .evict_cached_user(UserId::from_uuid(user));
    }
}

#[async_trait]
impl NotesService for Service {
    async fn list_spaces(&self, cx: &Ctx) -> Result<Vec<Space>, NotesError> {
        // The in-process port has no project parameter: every space the caller reaches.
        self.spaces_list_in(cx, Some("all")).await
    }

    async fn create_space(&self, cx: &Ctx, input: CreateSpace) -> Result<Space, NotesError> {
        self.spaces_create(cx, input, None).await
    }

    async fn update_space(
        &self,
        cx: &Ctx,
        id: SpaceId,
        patch: SpacePatch,
        expected: Option<Version>,
    ) -> Result<Space, NotesError> {
        self.spaces_update(cx, id.as_uuid(), patch, expected, None)
            .await
            .map_err(Into::into)
    }

    async fn archive_space(
        &self,
        cx: &Ctx,
        id: SpaceId,
        expected: Option<Version>,
    ) -> Result<Space, NotesError> {
        self.spaces_archive(cx, id.as_uuid(), expected, None)
            .await
            .map_err(Into::into)
    }

    async fn list_members(&self, cx: &Ctx, id: SpaceId) -> Result<Vec<SpaceMember>, NotesError> {
        self.members_list(cx, id.as_uuid()).await
    }

    async fn add_member(
        &self,
        cx: &Ctx,
        id: SpaceId,
        input: AddMember,
    ) -> Result<SpaceMember, NotesError> {
        self.member_add(cx, id.as_uuid(), input, None).await
    }

    async fn update_member(
        &self,
        cx: &Ctx,
        id: SpaceId,
        user: UserId,
        patch: MemberPatch,
    ) -> Result<SpaceMember, NotesError> {
        self.member_update(cx, id.as_uuid(), user.as_uuid(), patch, None)
            .await
    }

    async fn remove_member(&self, cx: &Ctx, id: SpaceId, user: UserId) -> Result<(), NotesError> {
        self.member_remove(cx, id.as_uuid(), user.as_uuid(), None)
            .await
    }

    async fn get(&self, cx: &Ctx, key: &str) -> Result<Note, NotesError> {
        Ok(self.page_get(cx, key).await?.note)
    }

    async fn changed_since(
        &self,
        cx: &Ctx,
        q: ChangedSince,
    ) -> Result<Vec<NoteChange>, NotesError> {
        Ok(self.page_changes(cx, q).await?)
    }

    async fn create(&self, cx: &Ctx, input: CreateNote) -> Result<Note, NotesError> {
        Ok(self.page_create(cx, input, None).await?.note)
    }

    async fn update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: NotePatch,
        expected: Option<Version>,
    ) -> Result<Note, NotesError> {
        Ok(self.page_update(cx, key, patch, expected, None).await?.note)
    }

    async fn move_note(&self, cx: &Ctx, key: &str, input: MoveNote) -> Result<Note, NotesError> {
        Ok(self.page_move(cx, key, input, None).await?.note)
    }

    async fn trash(&self, cx: &Ctx, key: &str) -> Result<(), NotesError> {
        Ok(self.page_trash(cx, key, None).await?)
    }

    async fn restore(&self, cx: &Ctx, key: &str) -> Result<Note, NotesError> {
        Ok(self.page_restore(cx, key, None).await?.note)
    }

    async fn attach(&self, cx: &Ctx, key: &str, input: AttachNote) -> Result<Note, NotesError> {
        Ok(self.page_attach(cx, key, input, true, None).await?.note)
    }

    async fn detach(&self, cx: &Ctx, key: &str, input: AttachNote) -> Result<Note, NotesError> {
        Ok(self.page_attach(cx, key, input, false, None).await?.note)
    }

    async fn tree(&self, cx: &Ctx, space: SpaceId) -> Result<Vec<TreeNode>, NotesError> {
        Ok(self.page_tree(cx, space.as_uuid()).await?)
    }

    async fn list_attached(&self, cx: &Ctx, reference: &str) -> Result<Vec<Note>, NotesError> {
        Ok(self
            .page_list_attached(cx, reference)
            .await?
            .into_iter()
            .map(|done| done.note)
            .collect())
    }

    async fn trash_list(&self, cx: &Ctx) -> Result<Vec<TrashedNote>, NotesError> {
        Ok(self.page_trash_list(cx).await?)
    }

    async fn content(
        &self,
        cx: &Ctx,
        key: &str,
        format: ContentFormat,
    ) -> Result<NoteContent, NotesError> {
        let request = ContentRequest {
            format,
            ..ContentRequest::default()
        };
        Ok(self.read_content(cx, key, request).await?.content)
    }

    async fn read_content(
        &self,
        cx: &Ctx,
        key: &str,
        request: ContentRequest,
    ) -> Result<ContentRead, NotesError> {
        Ok(self.note_content(cx, key, request).await?)
    }

    async fn export(&self, cx: &Ctx, key: &str) -> Result<NoteExport, NotesError> {
        Ok(self.note_export(cx, key).await?)
    }

    async fn edit(
        &self,
        cx: &Ctx,
        key: &str,
        input: EditRequest,
    ) -> Result<EditOutcome, NotesError> {
        self.note_edit(cx, key, input)
            .await
            .map(|(_, outcome)| outcome)
    }

    async fn edits(&self, cx: &Ctx, key: &str) -> Result<Vec<AgentEditRecord>, NotesError> {
        self.edit_list(cx, key, crate::edit::DEFAULT_EDIT_LIST)
            .await
    }

    async fn revert_edit(
        &self,
        cx: &Ctx,
        key: &str,
        edit: Uuid,
    ) -> Result<RevertOutcome, NotesError> {
        self.edit_revert(cx, key, edit)
            .await
            .map(|(_, outcome)| outcome)
    }
}
