//! Spaces and members (plan D3, D17): who may create which kind, the private space on first
//! list, settings, archive, member changes with the last-admin rule, the access notification
//! for the collaboration leader and the space events with their ACLs.

use serde_json::{Map, Value};
use std::collections::BTreeMap;
use uuid::Uuid;
use wrapt_authz::{Action, ProjectFacts, ProjectScope, project_visible};
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, Role};
use wrapt_core::refs::Ref;
use wrapt_core::{Ctx, FieldError, Version};
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, EventDraft, Subject, Visibility};
use wrapt_graph::{Acl, EntityMetaPatch, NewExternal};
use wrapt_identity::UserStatus;
use wrapt_notes_api::{
    AddMember, AgentPolicy, CreateSpace, FieldChange, MODULE, MemberPatch, NotesError, Space,
    SpaceArchivedV1, SpaceCreatedV1, SpaceId, SpaceKind, SpaceMember, SpaceMemberAddedV1,
    SpaceMemberRemovedV1, SpaceMemberRoleChangedV1, SpacePatch, SpaceRole, SpaceUpdatedV1,
    space_ref,
};

use crate::events::{
    SPACE_ARCHIVED, SPACE_CREATED, SPACE_MEMBER_ADDED, SPACE_MEMBER_REMOVED,
    SPACE_MEMBER_ROLE_CHANGED, SPACE_UPDATED,
};
use crate::repo::{self, Loaded, MemberRow, NewSpace, SpaceChanges, SpaceRow, Stamp};
use crate::roles::{Need, allows, effective_role};
use crate::service::{Failure, Service, require_module, stamp, unavailable};

/// The longest space name and icon, in characters (the table's checks).
const MAX_NAME: usize = 100;
const MAX_ICON: usize = 64;

fn invalid(pointer: &str, code: &str, message: &str) -> NotesError {
    NotesError::Invalid(vec![FieldError::new(pointer, code, message)])
}

fn check_name(name: &str) -> Result<&str, NotesError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(invalid("/name", "too_short", "The name must not be blank."));
    }
    if trimmed.chars().count() > MAX_NAME {
        return Err(invalid(
            "/name",
            "too_long",
            "The name must be at most 100 characters.",
        ));
    }
    Ok(trimmed)
}

fn check_icon(icon: &str) -> Result<&str, NotesError> {
    let trimmed = icon.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_ICON {
        return Err(invalid(
            "/icon",
            "invalid",
            "The icon must be 1 to 64 characters.",
        ));
    }
    Ok(trimmed)
}

fn check_default_role(role: SpaceRole) -> Result<(), NotesError> {
    if role == SpaceRole::Admin {
        return Err(invalid(
            "/default_role",
            "invalid",
            "The default role is viewer, commenter or editor.",
        ));
    }
    Ok(())
}

/// The role of `principal` in a loaded space; none when its project is out of reach or the module
/// is off there (ADR-0112: while isolation is off this adds nothing).
pub(crate) fn role_in(principal: &Principal, loaded: &Loaded) -> Option<SpaceRole> {
    let space = &loaded.space;
    let facts = ProjectFacts {
        project: space.project_id,
        scope: ProjectScope::PerProject,
        archived: false,
        project_admin: false,
        started_run: false,
    };
    if !project_visible(principal, MODULE, &facts) {
        return None;
    }
    effective_role(
        principal,
        space.kind,
        space.owner_id,
        space.default_role,
        loaded.member_row,
    )
}

fn to_space(row: SpaceRow, my_role: Option<SpaceRole>) -> Space {
    Space {
        id: SpaceId::from_uuid(row.id),
        reference: space_ref(SpaceId::from_uuid(row.id)),
        version: row.version,
        name: row.name,
        icon: row.icon,
        kind: row.kind,
        owner_id: row.owner_id.map(UserId::from_uuid),
        rank: row.rank,
        default_role: row.default_role,
        default_agent_policy: row.default_agent_policy,
        // Named (slug and name) by the service at its boundary, which looks the id up once.
        project: row.project_id.map(|id| wrapt_notes_api::ProjectRef {
            id,
            slug: String::new(),
            name: String::new(),
        }),
        my_role,
        member_count: row.member_count,
        created_at: row.created_at,
        updated_at: row.updated_at,
        archived_at: row.archived_at,
    }
}

fn to_member(row: &MemberRow) -> SpaceMember {
    SpaceMember {
        user_id: UserId::from_uuid(row.user_id),
        role: row.role,
        created_at: row.created_at,
        created_by: UserId::from_uuid(row.created_by),
    }
}

/// The ACL of a space's events and of its pages (plan D3): a workspace space is `org`, a
/// restricted space is the membership set `[space id]`, a private space is `[owner id]`.
pub(crate) fn space_acl(row: &SpaceRow) -> AclSnapshot {
    let mut snapshot = space_acl_plain(row);
    snapshot.project_id = row.project_id;
    snapshot
}

fn space_acl_plain(row: &SpaceRow) -> AclSnapshot {
    match row.kind {
        SpaceKind::Workspace => AclSnapshot::org(),
        SpaceKind::Restricted => AclSnapshot {
            project_id: None,
            also_projects: Vec::new(),
            shared_projects: Vec::new(),
            contacts: Vec::new(),
            besides_contacts: None,
            data_classes: Vec::new(),
            visibility: Visibility::Restricted,
            principals: vec![row.id],
            data_class: None,
        },
        SpaceKind::Private => AclSnapshot {
            project_id: None,
            also_projects: Vec::new(),
            shared_projects: Vec::new(),
            contacts: Vec::new(),
            besides_contacts: None,
            data_classes: Vec::new(),
            visibility: Visibility::Restricted,
            principals: row.owner_id.into_iter().collect(),
            data_class: None,
        },
    }
}

/// The graph ACL of a space entity: the same mapping as [`space_acl`], which never changes
/// because a space's kind and owner are immutable.
fn space_graph_acl(row: &SpaceRow) -> Acl {
    let snapshot = space_acl(row);
    Acl {
        visibility: match snapshot.visibility {
            Visibility::Org => wrapt_authz::Visibility::Org,
            Visibility::Restricted => wrapt_authz::Visibility::Restricted,
        },
        principals: snapshot.principals,
        data_class: None,
    }
}

/// Loads (locking) the space for a write that needs `need` and returns it with the caller's
/// role. Not readable is `NotFound`; readable but short of the role is `Forbidden`.
async fn lock_for(
    service: &Service,
    tx: &mut Tx,
    cx: &Ctx,
    id: Uuid,
    need: Need,
) -> Result<(Loaded, SpaceRole), NotesError> {
    let principal = cx.principal();
    require_module(principal, Action::Read, id)?;
    let loaded = repo::read_space(tx, principal.user_id.as_uuid(), id, true)
        .await?
        .ok_or(NotesError::NotFound)?;
    let role = role_in(principal, &loaded).ok_or(NotesError::NotFound)?;
    require_module(principal, Action::Write, id)?;
    if !allows(Some(role), need) {
        return Err(NotesError::Forbidden);
    }
    service
        .project_writable(cx, loaded.space.project_id)
        .await?;
    Ok((loaded, role))
}

impl Service {
    /// Registers a new space as the external graph entity `notes_space:<id>` (plan D3, F0), so
    /// responses that declare it as a resource pass the idempotent-replay guard. The title is the
    /// name; the ACL never changes.
    async fn register_space(&self, tx: &mut Tx, row: &SpaceRow) -> Result<(), NotesError> {
        let external = wrapt_core::refs::ExternalRef::new(
            wrapt_notes_api::SPACE_NAMESPACE,
            &row.id.to_string(),
        )
        .map_err(unavailable)?;
        self.deps
            .graph
            .register_external(
                tx,
                NewExternal {
                    id: row.id,
                    external,
                    title: row.name.clone(),
                    chip_state: None,
                    acl: space_graph_acl(row),
                },
            )
            .await
            .map_err(unavailable)?;
        // The graph row carries the space's project too (ADR-0112); an external registration has
        // no project argument, so it is set right after, in the same transaction.
        if let Some(project) = row.project_id {
            self.deps
                .graph
                .set_project(tx, &[row.id], project)
                .await
                .map_err(unavailable)?;
        }
        Ok(())
    }

    /// Names the project of a space (one directory lookup).
    pub(crate) async fn name_space(&self, space: &mut Space) -> Result<(), NotesError> {
        if let Some(id) = space.project.as_ref().map(|p| p.id) {
            space.project = self.project_names(&[id]).await?.remove(&id);
        }
        Ok(())
    }

    /// Emits `event_type` about `row` (its version is the one after the change) in `tx`.
    async fn emit_space(
        &self,
        tx: &mut Tx,
        event_type: &str,
        row: &SpaceRow,
        payload: &impl serde::Serialize,
        client_key: Option<&str>,
    ) -> Result<(), NotesError> {
        let reference: Ref = space_ref(SpaceId::from_uuid(row.id))
            .parse()
            .map_err(unavailable)?;
        let subject = Subject {
            reference,
            id: row.id,
            version: Some(row.version),
        };
        let mut facets = Map::new();
        facets.insert("space_id".to_owned(), Value::String(row.id.to_string()));
        facets.insert(
            "space_kind".to_owned(),
            Value::String(row.kind.as_str().to_owned()),
        );
        let mut draft = EventDraft::new(event_type, subject, payload, space_acl(row))
            .map_err(unavailable)?
            .facets(facets);
        if let Some(key) = client_key {
            draft = draft.client_key(key);
        }
        self.deps
            .events
            .emit(tx, draft)
            .await
            .map_err(unavailable)?;
        Ok(())
    }

    /// Creates the caller's private space when it does not exist. Skipped for agents and for
    /// callers without `notes:write`: a read must not write on behalf of a read-only token.
    ///
    /// Runs in the caller's transaction (the spaces list reads in the same one, PF-17) and says
    /// whether it wrote, so the caller commits instead of rolling back.
    ///
    /// The private space is per person and project (ADR-0112, PJ8a swapped the unique index).
    /// The `strict` refusal `notes.private_space_other_project` only remains for a lost race.
    pub(crate) async fn ensure_private_space(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        project: Uuid,
        strict: bool,
    ) -> Result<bool, NotesError> {
        let principal = cx.principal();
        if crate::service::is_agent(cx)
            || require_module(principal, Action::Write, Uuid::nil()).is_err()
        {
            return Ok(false);
        }
        let owner = principal.user_id.as_uuid();
        if repo::private_space_of(tx, owner, project).await?.is_some() {
            return Ok(false);
        }
        let id = Uuid::now_v7();
        let stamp = stamp(cx)?;
        let new = NewSpace {
            id,
            name: "Private",
            icon: None,
            kind: SpaceKind::Private,
            owner_id: Some(owner),
            default_role: SpaceRole::Editor,
            default_agent_policy: AgentPolicy::Direct,
            project_id: project,
        };
        if repo::insert_space(tx, &new, &stamp).await? {
            let row = repo::reload_space(tx, id).await?;
            self.register_space(tx, &row).await?;
            let payload = SpaceCreatedV1 {
                name: row.name.clone(),
                kind: row.kind,
                default_role: row.default_role,
                default_agent_policy: row.default_agent_policy,
            };
            self.emit_space(tx, SPACE_CREATED, &row, &payload, None)
                .await?;
            return Ok(true);
        }
        // Nothing was inserted: a concurrent first call in this project won, or the person's
        // private space is in another project.
        if strict
            && repo::private_space_of(tx, owner, project).await?.is_none()
            && repo::has_private_space(tx, owner).await?
        {
            return Err(crate::project_scope::private_space_other_project());
        }
        Ok(false)
    }

    /// [`spaces_list`](Self::spaces_list) for `?project=` (a slug or id, or `all`): the spaces of
    /// one project the caller reaches, and the caller's private space there on first use.
    pub(crate) async fn spaces_list_in(
        &self,
        cx: &Ctx,
        project: Option<&str>,
    ) -> Result<Vec<Space>, NotesError> {
        self.enabled(cx)?;
        // Guests hold no role in any space (plan D3): they see an empty list.
        if cx.principal().role == Role::Guest {
            return Ok(Vec::new());
        }
        require_module(cx.principal(), Action::Read, Uuid::nil())?;
        let principal = cx.principal();
        let named = self.list_project(cx, project).await?;
        // The project the private space is provisioned in: the named one, else the caller's
        // default; a caller with no default (several projects, none named) has none provisioned.
        let provision = match named {
            Some(id) => self
                .create_project(cx, Some(&id.to_string()))
                .await
                .ok()
                .map(|id| (id, true)),
            None => self
                .create_project(cx, None)
                .await
                .ok()
                .map(|id| (id, false)),
        };
        // One transaction: the private space is created in it when missing, then the list is read.
        let mut tx = self.begin(cx).await?;
        let wrote = match provision {
            Some((id, strict)) => self.ensure_private_space(&mut tx, cx, id, strict).await?,
            None => false,
        };
        let rows = repo::list_spaces(&mut tx, principal.user_id.as_uuid(), named).await?;
        if wrote {
            tx.commit().await.map_err(unavailable)?;
        } else {
            tx.rollback().await.map_err(unavailable)?;
        }
        let mut spaces: Vec<Space> = rows
            .into_iter()
            .filter_map(|loaded| {
                let role = role_in(principal, &loaded)?;
                Some(to_space(loaded.space, Some(role)))
            })
            .collect();
        let ids: Vec<Uuid> = spaces
            .iter()
            .filter_map(|s| s.project.as_ref().map(|p| p.id))
            .collect();
        let names = self.project_names(&ids).await?;
        for space in &mut spaces {
            if let Some(id) = space.project.as_ref().map(|p| p.id) {
                space.project = names.get(&id).cloned();
            }
        }
        Ok(spaces)
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn spaces_create(
        &self,
        cx: &Ctx,
        input: CreateSpace,
        client_key: Option<&str>,
    ) -> Result<Space, NotesError> {
        self.begin_mutation(cx)?;
        let principal = cx.principal();
        // A caller who cannot write the module cannot create in it.
        require_module(principal, Action::Write, Uuid::nil()).map_err(|e| match e {
            NotesError::NotFound => NotesError::Forbidden,
            other => other,
        })?;
        match input.kind {
            SpaceKind::Private => {
                return Err(invalid(
                    "/kind",
                    "invalid",
                    "A private space is created automatically for each person.",
                ));
            }
            SpaceKind::Workspace if principal.role != Role::Admin => {
                return Err(NotesError::Forbidden);
            }
            SpaceKind::Restricted if principal.role == Role::Guest => {
                return Err(NotesError::Forbidden);
            }
            _ => {}
        }
        let name = check_name(&input.name)?;
        let icon = input.icon.as_deref().map(check_icon).transpose()?;
        let default_role = input.default_role.unwrap_or(SpaceRole::Editor);
        check_default_role(default_role)?;
        let default_agent_policy = input.default_agent_policy.unwrap_or(AgentPolicy::Direct);
        // The project: the named one, else the caller's default (ADR-0112); the registry refuses an
        // archived project (409) and one with the module off (404).
        let project = self.create_project(cx, input.project.as_deref()).await?;

        let id = Uuid::now_v7();
        let stamp = stamp(cx)?;
        let mut tx = self.begin(cx).await?;
        let new = NewSpace {
            id,
            name,
            icon,
            kind: input.kind,
            owner_id: None,
            default_role,
            default_agent_policy,
            project_id: project,
        };
        repo::insert_space(&mut tx, &new, &stamp).await?;
        if input.kind == SpaceKind::Restricted {
            repo::insert_member(&mut tx, id, stamp.by, SpaceRole::Admin, &stamp).await?;
        }
        let row = repo::reload_space(&mut tx, id).await?;
        self.register_space(&mut tx, &row).await?;
        let payload = SpaceCreatedV1 {
            name: row.name.clone(),
            kind: row.kind,
            default_role: row.default_role,
            default_agent_policy: row.default_agent_policy,
        };
        self.emit_space(&mut tx, SPACE_CREATED, &row, &payload, client_key)
            .await?;
        tx.commit().await.map_err(unavailable)?;
        // The creator's principal now holds the new set.
        self.evict(stamp.by);
        let mut space = to_space(row, Some(SpaceRole::Admin));
        self.name_space(&mut space).await?;
        Ok(space)
    }

    #[tracing::instrument(skip_all, fields(space = %id))]
    pub(crate) async fn spaces_update(
        &self,
        cx: &Ctx,
        id: Uuid,
        patch: SpacePatch,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<Space, Failure> {
        self.begin_mutation(cx)?;
        let name = patch.name.as_deref().map(check_name).transpose()?;
        let icon = patch
            .icon
            .as_ref()
            .map(|i| i.as_deref().map(check_icon).transpose())
            .transpose()?;
        if let Some(role) = patch.default_role {
            check_default_role(role)?;
        }
        let mut tx = self.begin(cx).await?;
        let (loaded, role) = lock_for(self, &mut tx, cx, id, Need::Admin).await?;
        let space = &loaded.space;
        if let Some(expected) = expected.filter(|e| *e != space.version) {
            let mut current = to_space(loaded.space, Some(role));
            self.name_space(&mut current).await?;
            return Err(Failure::Stale {
                expected,
                current: Box::new(current),
            });
        }

        // Only the fields that really change are written and reported.
        let mut changes = BTreeMap::new();
        let mut write = SpaceChanges {
            name: None,
            icon: None,
            default_role: None,
            default_agent_policy: None,
        };
        if let Some(n) = name.filter(|n| *n != space.name) {
            changes.insert(
                "name".to_owned(),
                FieldChange {
                    from: Some(space.name.clone()),
                    to: Some(n.to_owned()),
                },
            );
            write.name = Some(n);
        }
        if let Some(i) = icon.filter(|i| i.map(str::to_owned) != space.icon) {
            changes.insert(
                "icon".to_owned(),
                FieldChange {
                    from: space.icon.clone(),
                    to: i.map(str::to_owned),
                },
            );
            write.icon = Some(i);
        }
        if let Some(r) = patch.default_role.filter(|r| *r != space.default_role) {
            changes.insert(
                "default_role".to_owned(),
                FieldChange {
                    from: Some(space.default_role.as_str().to_owned()),
                    to: Some(r.as_str().to_owned()),
                },
            );
            write.default_role = Some(r);
        }
        if let Some(p) = patch
            .default_agent_policy
            .filter(|p| *p != space.default_agent_policy)
        {
            changes.insert(
                "default_agent_policy".to_owned(),
                FieldChange {
                    from: Some(space.default_agent_policy.as_str().to_owned()),
                    to: Some(p.as_str().to_owned()),
                },
            );
            write.default_agent_policy = Some(p);
        }
        if changes.is_empty() {
            let mut space = to_space(loaded.space, Some(role));
            self.name_space(&mut space).await?;
            return Ok(space);
        }

        let stamp = stamp(cx)?;
        repo::update_space(&mut tx, id, &write, &stamp).await?;
        // The default role changes what members without a row can do in open pages.
        if write.default_role.is_some() {
            repo::notify_access(&mut tx, id).await?;
        }
        if let Some(name) = write.name {
            self.deps
                .graph
                .update_entity(
                    &mut tx,
                    id,
                    EntityMetaPatch {
                        title: Some(name.to_owned()),
                        chip_state: None,
                        acl: None,
                    },
                )
                .await?;
        }
        let row = repo::reload_space(&mut tx, id).await?;
        self.emit_space(
            &mut tx,
            SPACE_UPDATED,
            &row,
            &SpaceUpdatedV1 { changes },
            client_key,
        )
        .await?;
        tx.commit().await.map_err(unavailable)?;
        let mut space = to_space(row, Some(role));
        self.name_space(&mut space).await?;
        Ok(space)
    }

    #[tracing::instrument(skip_all, fields(space = %id))]
    pub(crate) async fn spaces_archive(
        &self,
        cx: &Ctx,
        id: Uuid,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<Space, Failure> {
        self.begin_mutation(cx)?;
        let mut tx = self.begin(cx).await?;
        let (loaded, role) = lock_for(self, &mut tx, cx, id, Need::Admin).await?;
        if let Some(expected) = expected.filter(|e| *e != loaded.space.version) {
            let mut current = to_space(loaded.space, Some(role));
            self.name_space(&mut current).await?;
            return Err(Failure::Stale {
                expected,
                current: Box::new(current),
            });
        }
        if loaded.space.kind == SpaceKind::Private {
            return Err(NotesError::Conflict("A private space cannot be archived.".into()).into());
        }
        if repo::space_has_pages(&mut tx, id).await? {
            return Err(NotesError::Conflict(
                "The space still holds pages; move or purge them first.".into(),
            )
            .into());
        }
        repo::archive_space(&mut tx, id, &stamp(cx)?).await?;
        self.deps.graph.archive(&mut tx, id).await?;
        repo::notify_access(&mut tx, id).await?;
        let row = repo::reload_space(&mut tx, id).await?;
        self.emit_space(
            &mut tx,
            SPACE_ARCHIVED,
            &row,
            &SpaceArchivedV1 {},
            client_key,
        )
        .await?;
        tx.commit().await.map_err(unavailable)?;
        let mut space = to_space(row, Some(role));
        self.name_space(&mut space).await?;
        Ok(space)
    }

    pub(crate) async fn members_list(
        &self,
        cx: &Ctx,
        id: Uuid,
    ) -> Result<Vec<SpaceMember>, NotesError> {
        self.enabled(cx)?;
        let principal = cx.principal();
        require_module(principal, Action::Read, id)?;
        let mut tx = self.begin(cx).await?;
        let loaded = repo::read_space(&mut tx, principal.user_id.as_uuid(), id, false)
            .await?
            .ok_or(NotesError::NotFound)?;
        role_in(principal, &loaded).ok_or(NotesError::NotFound)?;
        let rows = repo::members(&mut tx, id).await?;
        tx.rollback().await.map_err(unavailable)?;
        Ok(rows.iter().map(to_member).collect())
    }

    /// Whether removing or demoting `target` would leave a restricted space without an admin.
    /// A workspace space always has its organisation admins.
    async fn would_orphan(
        tx: &mut Tx,
        space: &SpaceRow,
        target: &MemberRow,
        new_role: Option<SpaceRole>,
    ) -> Result<bool, NotesError> {
        if space.kind != SpaceKind::Restricted
            || target.role != SpaceRole::Admin
            || new_role == Some(SpaceRole::Admin)
        {
            return Ok(false);
        }
        Ok(repo::count_admins(tx, space.id).await? <= 1)
    }

    #[tracing::instrument(skip_all, fields(space = %id))]
    pub(crate) async fn member_add(
        &self,
        cx: &Ctx,
        id: Uuid,
        input: AddMember,
        client_key: Option<&str>,
    ) -> Result<SpaceMember, NotesError> {
        self.begin_mutation(cx)?;
        let mut tx = self.begin(cx).await?;
        let (loaded, _) = lock_for(self, &mut tx, cx, id, Need::Admin).await?;
        if loaded.space.kind == SpaceKind::Private {
            return Err(invalid(
                "/user_id",
                "invalid",
                "A private space takes no other members.",
            ));
        }
        let user = self
            .deps
            .identity
            .user(input.user_id)
            .await
            .map_err(unavailable)?
            .filter(|u| u.status == UserStatus::Active && !u.is_system)
            .ok_or_else(|| invalid("/user_id", "unknown_user", "No such user."))?;
        if user.role == Role::Guest {
            return Err(invalid(
                "/user_id",
                "guest",
                "Guests cannot be members of a space.",
            ));
        }
        let stamp = stamp(cx)?;
        let target = input.user_id.as_uuid();
        if !repo::insert_member(&mut tx, id, target, input.role, &stamp).await? {
            return Err(NotesError::Conflict(
                "The user is already a member of the space.".into(),
            ));
        }
        repo::touch_space(&mut tx, id, &stamp).await?;
        repo::notify_access(&mut tx, id).await?;
        let row = repo::reload_space(&mut tx, id).await?;
        let payload = SpaceMemberAddedV1 {
            user_id: target,
            role: input.role,
        };
        self.emit_space(&mut tx, SPACE_MEMBER_ADDED, &row, &payload, client_key)
            .await?;
        let member = repo::member(&mut tx, id, target)
            .await?
            .ok_or_else(|| unavailable("a member row vanished inside its transaction"))?;
        tx.commit().await.map_err(unavailable)?;
        self.evict(target);
        Ok(to_member(&member))
    }

    #[tracing::instrument(skip_all, fields(space = %id))]
    pub(crate) async fn member_update(
        &self,
        cx: &Ctx,
        id: Uuid,
        user: Uuid,
        patch: MemberPatch,
        client_key: Option<&str>,
    ) -> Result<SpaceMember, NotesError> {
        self.begin_mutation(cx)?;
        let mut tx = self.begin(cx).await?;
        let (loaded, _) = lock_for(self, &mut tx, cx, id, Need::Admin).await?;
        let current = repo::member(&mut tx, id, user)
            .await?
            .ok_or(NotesError::NotFound)?;
        if current.role == patch.role {
            return Ok(to_member(&current));
        }
        if Self::would_orphan(&mut tx, &loaded.space, &current, Some(patch.role)).await? {
            return Err(NotesError::Conflict(
                "A space keeps at least one admin.".into(),
            ));
        }
        let stamp = stamp(cx)?;
        repo::set_member_role(&mut tx, id, user, patch.role).await?;
        repo::touch_space(&mut tx, id, &stamp).await?;
        repo::notify_access(&mut tx, id).await?;
        let row = repo::reload_space(&mut tx, id).await?;
        let payload = SpaceMemberRoleChangedV1 {
            user_id: user,
            from: current.role,
            to: patch.role,
        };
        self.emit_space(
            &mut tx,
            SPACE_MEMBER_ROLE_CHANGED,
            &row,
            &payload,
            client_key,
        )
        .await?;
        let member = repo::member(&mut tx, id, user)
            .await?
            .ok_or_else(|| unavailable("a member row vanished inside its transaction"))?;
        tx.commit().await.map_err(unavailable)?;
        self.evict(user);
        Ok(to_member(&member))
    }

    #[tracing::instrument(skip_all, fields(space = %id))]
    pub(crate) async fn member_remove(
        &self,
        cx: &Ctx,
        id: Uuid,
        user: Uuid,
        client_key: Option<&str>,
    ) -> Result<(), NotesError> {
        self.begin_mutation(cx)?;
        let mut tx = self.begin(cx).await?;
        let (loaded, _) = lock_for(self, &mut tx, cx, id, Need::Admin).await?;
        let current = repo::member(&mut tx, id, user)
            .await?
            .ok_or(NotesError::NotFound)?;
        if Self::would_orphan(&mut tx, &loaded.space, &current, None).await? {
            return Err(NotesError::Conflict(
                "A space keeps at least one admin.".into(),
            ));
        }
        let stamp: Stamp = stamp(cx)?;
        repo::delete_member(&mut tx, id, user).await?;
        repo::touch_space(&mut tx, id, &stamp).await?;
        repo::notify_access(&mut tx, id).await?;
        let row = repo::reload_space(&mut tx, id).await?;
        let payload = SpaceMemberRemovedV1 {
            user_id: user,
            role: current.role,
        };
        self.emit_space(&mut tx, SPACE_MEMBER_REMOVED, &row, &payload, client_key)
            .await?;
        tx.commit().await.map_err(unavailable)?;
        self.evict(user);
        Ok(())
    }
}
