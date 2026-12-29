//! Pages: create, read, patch, tree and attachments (plan D3, D4, D16, D17, D18).
//!
//! Every read selects the page together with the Content predicate in one statement; every write
//! locks the page with the predicate first, then checks the caller's role in the page's space.
//! Hierarchy writes (create here; move, trash and restore in `tree`) take the space's tree lock
//! before any parent or subtree check. Events are emitted inside the writing transaction.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Map, Value};
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::{
    Action, ProjectDecision, ProjectFacts, ProjectScope, Resource, Scope, WriteDecision,
    agent_write_policy, decide_in_project,
};
use wrapt_core::actor::{Actor, ActorKind};
use wrapt_core::id::UserId;
use wrapt_core::principal::{DataClass, Principal};
use wrapt_core::refs::Ref;
use wrapt_core::{Ctx, FieldError, Version};
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_doc_format::{Node, ensure_ids, parse, yjs};
use wrapt_events::{AclSnapshot, EventDraft, Subject};
use wrapt_graph::{
    Access, Acl, EntityMetaPatch, LinkDirection, LinkKey, LinkSource, LinksQuery, NewEntity,
    NewLink, ResolveState,
};
use wrapt_notes_api::{
    AgentPolicy, AttachNote, AttachedRef, Attribution, Breadcrumb, CHANGED_SINCE_MAX, ChangedSince,
    CreateNote, MODULE, Note, NoteAttachmentV1, NoteChange, NoteCreatedV1, NoteId, NotePatch,
    NoteRenamedV1, NoteSpace, NoteUpdatedV1, NoteVisibility, NotesError, PREFIX, SpaceId,
    SpaceKind, SpaceRole, TrashedNote, TreeNode,
};
use yrs::{Transact, WriteTxn};

use crate::SCHEMA;
use crate::events::{NOTE_ATTACHED, NOTE_CREATED, NOTE_DETACHED, NOTE_RENAMED, NOTE_UPDATED};
use crate::page_sql::{
    self, Group, Life, Loaded, MetaChanges, NewNote, NoteRow, PageSpace, Which, parse_key,
};
use crate::projection;
use crate::repo::{self, SpaceRow};
use crate::roles::{Need, allows, effective_role};
use crate::service::{Failure, Service, require_module, stamp, unavailable};
use crate::spaces::role_in;
use crate::tool_request::ToolRequest;

/// The longest initial Markdown body (1 MB).
pub(crate) const MAX_MARKDOWN: usize = 1024 * 1024;
/// The most references a page can be created attached to.
pub(crate) const MAX_ATTACH: usize = 20;
/// The default title.
const UNTITLED: &str = "Untitled";
/// The longest title and icon, in characters (the table's checks).
const MAX_TITLE: usize = 255;
const MAX_ICON: usize = 64;

fn invalid(pointer: &str, code: &str, message: &str) -> NotesError {
    NotesError::Invalid(vec![FieldError::new(pointer, code, message)])
}

pub(crate) fn check_title(title: &str) -> Result<&str, NotesError> {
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

/// An unreadable and an unknown attach target look the same (no existence leak).
fn bad_target(pointer: &str) -> NotesError {
    invalid(
        pointer,
        "invalid_target",
        "The target must be an entity you can read.",
    )
}

/// A page with the ids its response shows content of (`Versioned::resource`).
#[derive(Debug, Clone)]
pub(crate) struct Done {
    pub(crate) note: Note,
    pub(crate) resources: Vec<Uuid>,
}

/// The page ACL a space maps to (plan D3): `(visibility, principals)`. The shares that reach a
/// page come on top (`shares::refresh`).
pub(crate) fn page_acl(space: &SpaceRow) -> (&'static str, Vec<Uuid>) {
    base_acl(space.kind, space.id, space.owner_id)
}

/// [`page_acl`] from the facts a page read carries.
pub(crate) fn base_acl(
    kind: SpaceKind,
    space: Uuid,
    owner: Option<Uuid>,
) -> (&'static str, Vec<Uuid>) {
    match kind {
        SpaceKind::Workspace => ("org", Vec::new()),
        SpaceKind::Restricted => ("restricted", vec![space]),
        SpaceKind::Private => ("restricted", owner.into_iter().collect()),
    }
}

/// The ACL columns of a row as the graph wants them.
pub(crate) fn row_graph_acl(row: &NoteRow) -> Result<Acl, NotesError> {
    Ok(Acl {
        visibility: wrapt_authz::Visibility::parse(&row.visibility)
            .ok_or_else(|| unavailable("a page with an unknown visibility"))?,
        principals: row.acl_principals.clone(),
        data_class: row
            .data_class
            .as_deref()
            .map(str::parse::<DataClass>)
            .transpose()
            .map_err(unavailable)?,
    })
}

/// The ACL columns of a row as an event snapshot.
pub(crate) fn row_acl(row: &NoteRow) -> Result<AclSnapshot, NotesError> {
    let acl = row_graph_acl(row)?;
    let mut snapshot = snapshot(&acl);
    snapshot.project_id = row.project_id;
    Ok(snapshot)
}

pub(crate) fn snapshot(acl: &Acl) -> AclSnapshot {
    AclSnapshot {
        project_id: None,
        also_projects: Vec::new(),
        shared_projects: Vec::new(),
        contacts: Vec::new(),
        besides_contacts: None,
        data_classes: Vec::new(),
        visibility: match acl.visibility {
            wrapt_authz::Visibility::Org => wrapt_events::Visibility::Org,
            wrapt_authz::Visibility::Restricted => wrapt_events::Visibility::Restricted,
        },
        principals: acl.principals.clone(),
        data_class: acl.data_class.map(|c| c.to_string()),
    }
}

/// `decide` on the page as a resource.
pub(crate) fn require_row(
    principal: &Principal,
    action: Action,
    row: &NoteRow,
) -> Result<(), NotesError> {
    let acl = row_graph_acl(row)?;
    let resource = Resource {
        id: row.id,
        module: MODULE,
        visibility: acl.visibility,
        acl_principals: &acl.principals,
        data_class: acl.data_class,
    };
    // Membership of the row's project and the module switch come first (ADR-0112); while
    // isolation is off this is exactly `require`. An archived project is checked by
    // `Service::project_writable`, which needs the registry.
    let facts = ProjectFacts {
        project: row.project_id,
        scope: ProjectScope::PerProject,
        archived: false,
        project_admin: false,
        started_run: false,
    };
    match decide_in_project(principal, action, &resource, &facts) {
        ProjectDecision::Allow => Ok(()),
        ProjectDecision::NotFound => Err(NotesError::NotFound),
        ProjectDecision::Forbidden(_) => Err(NotesError::Forbidden),
        ProjectDecision::Conflict => Err(NotesError::ProjectArchived),
    }
}

/// The caller's role on the page: the higher of the role through the space and of a share that
/// reaches the page (NTS-FR-91). A share never lowers what the space gives.
pub(crate) fn page_role(principal: &Principal, space: &PageSpace) -> Option<SpaceRole> {
    space_role(principal, space).max(space.share_role)
}

/// The caller's role through the page's space alone. Where a page hangs, whether it lives and who
/// has it are the space's business: a share gives none of that.
pub(crate) fn space_role(principal: &Principal, space: &PageSpace) -> Option<SpaceRole> {
    effective_role(
        principal,
        space.kind,
        space.owner_id,
        space.default_role,
        space.member_role,
    )
}

/// Reads access: `NotFound` without a role, then `decide(Read)`.
pub(crate) fn read_role(principal: &Principal, loaded: &Loaded) -> Result<SpaceRole, NotesError> {
    let role = page_role(principal, &loaded.space).ok_or(NotesError::NotFound)?;
    require_row(principal, Action::Read, &loaded.row)?;
    Ok(role)
}

/// Write access (role at least editor and `decide(Write)`); returns the role.
pub(crate) fn write_role(principal: &Principal, loaded: &Loaded) -> Result<SpaceRole, NotesError> {
    let role = read_role(principal, loaded)?;
    require_row(principal, Action::Write, &loaded.row)?;
    if !allows(Some(role), Need::Write) {
        return Err(NotesError::Forbidden);
    }
    Ok(role)
}

/// [`write_role`] through the space: for moving, ordering, trashing and restoring a page.
pub(crate) fn space_write_role(principal: &Principal, loaded: &Loaded) -> Result<(), NotesError> {
    write_role(principal, loaded)?;
    if !allows(space_role(principal, &loaded.space), Need::Write) {
        return Err(NotesError::Forbidden);
    }
    Ok(())
}

fn attribution(user: Uuid, via: &Value) -> Result<(Attribution, ActorKind), NotesError> {
    let actor: Actor = serde_json::from_value(via.clone()).map_err(unavailable)?;
    let kind = actor.kind();
    Ok((
        Attribution {
            user_id: UserId::from_uuid(user),
            via: actor,
        },
        kind,
    ))
}

/// The agent policy in force: the page's own, the nearest ancestor's, or the space's.
pub(crate) fn effective_policy(loaded: &Loaded) -> Result<AgentPolicy, NotesError> {
    if let Some(own) = &loaded.row.agent_policy {
        return AgentPolicy::parse(own).ok_or_else(|| unavailable("an unknown agent policy"));
    }
    Ok(loaded
        .ancestors
        .iter()
        .find_map(|a| a.agent_policy)
        .unwrap_or(loaded.space.default_agent_policy))
}

/// The `Note` DTO of a page loaded for `principal`.
pub(crate) fn to_note(
    principal: &Principal,
    loaded: &Loaded,
    attached: Vec<AttachedRef>,
) -> Result<(Note, Vec<Uuid>), NotesError> {
    let r = &loaded.row;
    let (created_by, created_kind) = attribution(r.created_by, &r.created_via)?;
    let (updated_by, _) = attribution(r.updated_by, &r.updated_via)?;
    // Only the ancestors the caller can read are listed (the others are skipped, the readable ones
    // above them stay): a grant limited to some pages must not reveal the keys or titles of the
    // rest. Policy resolution keeps using the whole chain.
    let mut breadcrumbs: Vec<Breadcrumb> = loaded
        .ancestors
        .iter()
        .filter(|a| a.readable)
        .map(|a| Breadcrumb {
            key: format!("{PREFIX}-{}", a.number),
            title: a.title.clone(),
        })
        .collect();
    breadcrumbs.reverse();
    let key = r.key();
    let space_role = space_role(principal, &loaded.space);
    let note = Note {
        id: NoteId::from_uuid(r.id),
        reference: key.clone(),
        url: format!("/notes/{key}"),
        key,
        version: r.version,
        created_at: r.created_at,
        updated_at: r.updated_at,
        created_by,
        updated_by,
        archived_at: r.archived_at,
        deleted_at: r.deleted_at,
        number: r.number,
        space: NoteSpace {
            id: SpaceId::from_uuid(r.space_id),
            // Somebody who got one page must not learn the name of the teamspace it is in.
            name: space_role.map(|_| loaded.space.name.clone()),
            kind: loaded.space.kind,
        },
        // Named (slug and name) by `present`, which looks the id up once.
        project: r.project_id.map(|id| wrapt_notes_api::ProjectRef {
            id,
            slug: String::new(),
            name: String::new(),
        }),
        parent: loaded
            .parent_number
            .filter(|_| loaded.parent_readable)
            .map(|n| format!("{PREFIX}-{n}")),
        breadcrumbs,
        title: r.title.clone(),
        icon: r.icon.clone(),
        owner_id: UserId::from_uuid(r.owner_id),
        agent_policy: r
            .agent_policy
            .as_deref()
            .map(|p| AgentPolicy::parse(p).ok_or_else(|| unavailable("an unknown agent policy")))
            .transpose()?,
        effective_agent_policy: effective_policy(loaded)?,
        doc_version: loaded.doc_version,
        attached,
        created_by_agent: created_kind == ActorKind::Agent,
        role: space_role
            .max(loaded.space.share_role)
            .unwrap_or(SpaceRole::Viewer),
        space_role,
        share_count: loaded.share_count,
    };
    // What the answer names: a replay of it asks whether the caller can read all of these, so the
    // page above is one of them only when the answer has it.
    let mut resources = vec![r.id];
    resources.extend(r.parent_id.filter(|_| loaded.parent_readable));
    Ok((note, resources))
}

/// A create request that carries a service-level idempotency key: who asked (a person, or an
/// agent subject and the user it acts for), the key and the canonical request.
#[derive(Clone)]
struct KeyedRequest {
    actor_key: String,
    key: String,
    json: String,
}

fn notes_write() -> Result<Scope, NotesError> {
    "notes:write".parse().map_err(unavailable)
}

/// The keyed request of `input`, if it has a key. The canonical form leaves the key out.
fn request_of(input: &CreateNote, cx: &Ctx) -> Result<Option<KeyedRequest>, NotesError> {
    let Some(key) = &input.idempotency_key else {
        return Ok(None);
    };
    if key.is_empty() || key.chars().count() > 200 {
        return Err(invalid(
            "/idempotency_key",
            "invalid",
            "The idempotency key must be 1 to 200 characters.",
        ));
    }
    let user = cx.actor().user_id().as_uuid();
    let actor_key = match &cx.principal().agent {
        Some(agent) => format!("agent:{}:{user}", agent.subject),
        None => format!("user:{user}"),
    };
    let canonical = CreateNote {
        idempotency_key: None,
        ..input.clone()
    };
    Ok(Some(KeyedRequest {
        actor_key,
        key: key.clone(),
        json: serde_json::to_string(&canonical).map_err(unavailable)?,
    }))
}

/// What the create path computed before it opens a transaction.
#[derive(Clone)]
struct Prepared {
    title: String,
    icon: Option<String>,
    node: Node,
    update: Vec<u8>,
    attach_to: Vec<String>,
    after: Option<Which>,
    before: Option<Which>,
    parent: Option<Which>,
    /// The `project` the request named, which must be the space's (ADR-0112).
    project: Option<String>,
}

/// The initial document: the parsed Markdown or one empty paragraph, with fresh block ids.
pub(crate) fn initial_document(markdown: Option<&str>) -> Node {
    let mut doc = match markdown {
        Some(text) if !text.trim().is_empty() => parse(text),
        _ => Node::with_content("doc", vec![Node::new("paragraph")]),
    };
    if doc.content.is_empty() {
        doc.content.push(Node::new("paragraph"));
    }
    ensure_ids(&mut doc);
    doc
}

/// The Yjs v1 update that holds `doc` from an empty document.
pub(crate) fn encode_document(doc: &Node) -> Vec<u8> {
    let ydoc = yjs::new_doc(None);
    {
        let mut txn = ydoc.transact_mut();
        let fragment = txn.get_or_insert_xml_fragment(yjs::FIELD);
        yjs::write(&mut txn, &fragment, doc);
    }
    yjs::encode_state(&ydoc)
}

fn anchor(pointer: &str, key: Option<&str>) -> Result<Option<Which>, NotesError> {
    key.map(|k| parse_key(k).ok_or_else(|| invalid(pointer, "invalid", "Not the key of a page.")))
        .transpose()
}

fn prepare(input: &CreateNote) -> Result<Prepared, NotesError> {
    let title = match &input.title {
        Some(t) => check_title(t)?.to_owned(),
        None => UNTITLED.to_owned(),
    };
    let icon = input
        .icon
        .as_deref()
        .map(|i| check_icon(i).map(str::to_owned))
        .transpose()?;
    if let Some(markdown) = &input.markdown
        && markdown.len() > MAX_MARKDOWN
    {
        return Err(invalid(
            "/markdown",
            "too_long",
            "The Markdown must be at most 1 MB.",
        ));
    }
    if input.attach_to.len() > MAX_ATTACH {
        return Err(invalid(
            "/attach_to",
            "too_many",
            "A page can be created attached to at most 20 references.",
        ));
    }
    if input.after.is_some() && input.before.is_some() {
        return Err(invalid(
            "/before",
            "conflict",
            "Give `after` or `before`, not both.",
        ));
    }
    let node = initial_document(input.markdown.as_deref());
    let update = encode_document(&node);
    Ok(Prepared {
        title,
        icon,
        update,
        node,
        attach_to: input.attach_to.clone(),
        after: anchor("/after", input.after.as_deref())?,
        before: anchor("/before", input.before.as_deref())?,
        parent: anchor("/parent", input.parent.as_deref())?,
        project: input
            .project
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_owned),
    })
}

impl Service {
    /// Emits `event_type` about a page (its version is the one after the change) in `tx`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn emit_note(
        &self,
        tx: &mut Tx,
        event_type: &str,
        row: &NoteRow,
        kind: SpaceKind,
        payload: &impl Serialize,
        acl: AclSnapshot,
        client_key: Option<&str>,
    ) -> Result<(), Failure> {
        let draft = note_draft(event_type, row, kind, payload, acl, client_key)?;
        self.deps.events.emit(tx, draft).await?;
        Ok(())
    }

    /// Writes the drafts of several pages' events with one statement, in order.
    pub(crate) async fn emit_notes(
        &self,
        tx: &mut Tx,
        drafts: Vec<EventDraft>,
    ) -> Result<(), Failure> {
        self.deps.events.emit_many(tx, drafts).await?;
        Ok(())
    }

    /// The query of the entities a page is attached to.
    fn attached_query() -> LinksQuery {
        LinksQuery {
            direction: LinkDirection::Out,
            kind: Some("attached".to_owned()),
            limit: LinksQuery::MAX_LIMIT,
            ..LinksQuery::default()
        }
    }

    /// The attached entities of a link list, as chips with their ids.
    fn attached_chips(items: Vec<wrapt_graph::LinkItem>) -> Vec<(AttachedRef, Uuid)> {
        items
            .into_iter()
            .map(|item| {
                (
                    AttachedRef {
                        reference: item.other.canonical_ref.to_string(),
                        title: Some(item.other.title),
                    },
                    item.other.id,
                )
            })
            .collect()
    }

    /// The entities a page is attached to that `principal` may read, with their ids.
    pub(crate) async fn attached_of(
        &self,
        tx: &mut Tx,
        principal: &Principal,
        note: Uuid,
    ) -> Result<Vec<(AttachedRef, Uuid)>, Failure> {
        let query = Self::attached_query();
        // A page the graph does not know (or the viewer cannot read) has nothing attached.
        let page = match self.deps.graph.links(tx, principal, note, &query).await {
            Ok(page) => page,
            Err(wrapt_graph::GraphError::NotFound) => return Ok(Vec::new()),
            Err(other) => return Err(other.into()),
        };
        Ok(Self::attached_chips(page.items))
    }

    /// The finished response for a loaded page: the DTO and the ids it shows content of.
    pub(crate) async fn present(
        &self,
        tx: &mut Tx,
        principal: &Principal,
        loaded: &Loaded,
    ) -> Result<Done, Failure> {
        let attached = self.attached_of(tx, principal, loaded.row.id).await?;
        let mut done = Self::done(principal, loaded, attached)?;
        if let Some(id) = loaded.row.project_id {
            done.note.project = self.project_names(&[id]).await?.remove(&id);
        }
        Ok(done)
    }

    /// [`present`](Self::present) for many pages: the attached entities of all of them in one
    /// graph read (`links_for_many`), so the statement count does not depend on the number of
    /// pages (PF-17).
    pub(crate) async fn present_many(
        &self,
        tx: &mut Tx,
        principal: &Principal,
        loaded: &[&Loaded],
    ) -> Result<Vec<Done>, Failure> {
        let ids: Vec<Uuid> = loaded.iter().map(|l| l.row.id).collect();
        let mut links = self
            .deps
            .graph
            .links_for_many(tx, principal, &ids, &Self::attached_query())
            .await?;
        let projects: Vec<Uuid> = loaded.iter().filter_map(|l| l.row.project_id).collect();
        let names = self.project_names(&projects).await?;
        loaded
            .iter()
            .map(|l| {
                // A page the graph does not return has nothing attached, as for one page.
                let attached = Self::attached_chips(links.remove(&l.row.id).unwrap_or_default());
                let mut done = Self::done(principal, l, attached)?;
                if let Some(id) = l.row.project_id {
                    done.note.project = names.get(&id).cloned();
                }
                Ok(done)
            })
            .collect()
    }

    fn done(
        principal: &Principal,
        loaded: &Loaded,
        attached: Vec<(AttachedRef, Uuid)>,
    ) -> Result<Done, Failure> {
        let ids: Vec<Uuid> = attached.iter().map(|(_, id)| *id).collect();
        let refs: Vec<AttachedRef> = attached.into_iter().map(|(a, _)| a).collect();
        let (note, mut resources) = to_note(principal, loaded, refs)?;
        resources.extend(ids);
        resources.sort_unstable();
        resources.dedup();
        Ok(Done { note, resources })
    }

    /// Reads the live page `key` names for the caller.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn page_get(&self, cx: &Ctx, key: &str) -> Result<Done, Failure> {
        self.enabled(cx)?;
        let which = parse_key(key).ok_or(NotesError::NotFound)?;
        let principal = cx.principal();
        let mut tx = self.begin(cx).await?;
        let loaded = page_sql::load(&mut tx, principal, which, Life::Live, false)
            .await?
            .ok_or(NotesError::NotFound)?;
        read_role(principal, &loaded)?;
        let done = self.present(&mut tx, principal, &loaded).await?;
        tx.rollback().await.map_err(unavailable)?;
        Ok(done)
    }

    /// Creates a page.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn page_create(
        &self,
        cx: &Ctx,
        input: CreateNote,
        client_key: Option<&str>,
    ) -> Result<Done, Failure> {
        self.page_create_request(cx, input, client_key).await
    }

    /// MCP creation retains the original outcome across policy routes, with AG7's page ledger.
    pub(crate) async fn page_create_tool(
        &self,
        cx: &Ctx,
        input: CreateNote,
        args: &Value,
    ) -> Result<Value, Failure> {
        self.enabled(cx)?;
        if crate::service::is_agent(cx)
            && agent_write_policy(cx.principal(), notes_write()?) != WriteDecision::Apply
        {
            return Err(NotesError::NotForAgents.into());
        }
        let prepared = prepare(&input)?;
        let mut creation = request_of(&input, cx)?;
        if let Some(request) = &mut creation {
            request.json = serde_json::to_string(&("notes.create", args)).map_err(unavailable)?;
        }
        let request = ToolRequest::new(cx, "notes.create", args)?;
        let space_id = input.space_id.as_uuid();
        let (service, caller) = (self.clone(), cx.clone());
        retry_tx(
            &self.deps.db,
            SCHEMA,
            cx,
            &RetryPolicy::default(),
            move |tx| {
                let (service, cx, prepared, creation, request) = (
                    service.clone(),
                    caller.clone(),
                    prepared.clone(),
                    creation.clone(),
                    request.clone(),
                );
                Box::pin(async move {
                    if let Some(value) = request.replay(tx).await? {
                        return Ok(value);
                    }
                    let done = service
                        .create_in(tx, &cx, space_id, prepared, creation.as_ref(), None)
                        .await?;
                    let value = serde_json::json!({
                        "status":"applied", "ref":done.note.key,
                        "version":done.note.version, "title":done.note.title,
                    });
                    request.record(tx, &cx, &value).await?;
                    Ok::<_, Failure>(value)
                })
            },
        )
        .await
    }

    async fn page_create_request(
        &self,
        cx: &Ctx,
        input: CreateNote,
        client_key: Option<&str>,
    ) -> Result<Done, Failure> {
        self.enabled(cx)?;
        if crate::service::is_agent(cx) {
            // AG7 D10: agents create pages only under a `direct` caller policy; the
            // destination's policy is checked inside the transaction, before any write.
            if agent_write_policy(cx.principal(), notes_write()?) != WriteDecision::Apply {
                return Err(NotesError::NotForAgents.into());
            }
        }
        let prepared = prepare(&input)?;
        let request = request_of(&input, cx)?;
        let space_id = input.space_id.as_uuid();
        let (service, caller) = (self.clone(), cx.clone());
        let client_key = client_key.map(str::to_owned);
        retry_tx(
            &self.deps.db,
            SCHEMA,
            cx,
            &RetryPolicy::default(),
            move |tx| {
                let (service, cx, prepared, client_key, request) = (
                    service.clone(),
                    caller.clone(),
                    prepared.clone(),
                    client_key.clone(),
                    request.clone(),
                );
                Box::pin(async move {
                    service
                        .create_in(
                            tx,
                            &cx,
                            space_id,
                            prepared,
                            request.as_ref(),
                            client_key.as_deref(),
                        )
                        .await
                })
            },
        )
        .await
    }

    /// Creates as the proposal author in the reviewer's transaction after authorization.
    pub(crate) async fn create_approved_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        input: &CreateNote,
        author: Actor,
    ) -> Result<Done, Failure> {
        self.approved(author)
            .create_in(
                tx,
                cx,
                input.space_id.as_uuid(),
                prepare(input)?,
                None,
                None,
            )
            .await
    }

    /// Authoritative destination policy and ACL for every creation submission path.
    pub(crate) async fn creation_destination(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        input: &CreateNote,
    ) -> Result<(AgentPolicy, wrapt_shell_api::ProposalAcl), Failure> {
        self.creation_destination_access(tx, cx, input, true).await
    }

    /// A creation diff is readable with the destination's read scope, role, ACL and data class.
    pub(crate) async fn read_creation_destination(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        input: &CreateNote,
    ) -> Result<(), Failure> {
        self.creation_destination_access(tx, cx, input, false)
            .await?;
        Ok(())
    }

    async fn creation_destination_access(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        input: &CreateNote,
        write: bool,
    ) -> Result<(AgentPolicy, wrapt_shell_api::ProposalAcl), Failure> {
        self.enabled(cx)?;
        let _ = prepare(input)?;
        let id = input.space_id.as_uuid();
        let p = cx.principal();
        require_module(p, Action::Read, id)?;
        let space = repo::read_space(tx, p.user_id.as_uuid(), id, false)
            .await?
            .ok_or(NotesError::NotFound)?;
        if write {
            require_module(p, Action::Write, id)?;
        }
        let (policy, acl) = if let Some(parent) = &input.parent {
            let which = parse_key(parent).ok_or(NotesError::NotFound)?;
            let loaded = page_sql::load(tx, p, which, Life::Live, false)
                .await?
                .ok_or(NotesError::NotFound)?;
            // Under a page the role on that page counts: the space's or a share's.
            if write {
                write_role(p, &loaded)?;
            } else {
                read_role(p, &loaded)?;
            }
            if loaded.row.space_id != id {
                return Err(NotesError::NotFound.into());
            }
            (effective_policy(&loaded)?, row_graph_acl(&loaded.row)?)
        } else {
            let role = role_in(p, &space).ok_or(NotesError::NotFound)?;
            if write && !allows(Some(role), Need::Write) {
                return Err(NotesError::Forbidden.into());
            }
            let (visibility, principals) = page_acl(&space.space);
            (
                space.space.default_agent_policy,
                Acl {
                    visibility: wrapt_authz::Visibility::parse(visibility)
                        .ok_or_else(|| unavailable("invalid destination visibility"))?,
                    principals,
                    data_class: None,
                },
            )
        };
        for target in &input.attach_to {
            self.resolve_target(tx, p, target, "/attach_to").await?;
        }
        Ok((
            policy,
            wrapt_shell_api::ProposalAcl {
                visibility: acl.visibility,
                acl_principals: acl.principals,
                data_class: acl.data_class,
            },
        ))
    }

    async fn create_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        space_id: Uuid,
        prepared: Prepared,
        request: Option<&KeyedRequest>,
        client_key: Option<&str>,
    ) -> Result<Done, Failure> {
        let principal = cx.principal();
        let caller = principal.user_id.as_uuid();
        require_module(principal, Action::Read, space_id)?;
        // Not readable is the same `404` whether or not the space exists. Somebody without a role
        // in the space can still have one on the parent, through a share (NTS-FR-91).
        let early = repo::read_space(tx, caller, space_id, false)
            .await?
            .ok_or(NotesError::NotFound)?;
        if role_in(principal, &early).is_none() && prepared.parent.is_none() {
            return Err(NotesError::NotFound.into());
        }
        // The tree lock comes before any parent check; the space row is then held shared so a
        // role change waits for this create.
        page_sql::lock_tree(tx, &[space_id]).await?;
        let loaded = repo::read_space_shared(tx, caller, space_id)
            .await?
            .ok_or(NotesError::NotFound)?;
        let in_space = role_in(principal, &loaded);
        let parent = match prepared.parent {
            Some(which) => page_sql::load(tx, principal, which, Life::Live, false)
                .await?
                .filter(|p| p.row.space_id == space_id),
            None => None,
        };
        // Under a page the role on that page counts, which a share can raise.
        let role = in_space
            .max(parent.as_ref().and_then(|p| page_role(principal, &p.space)))
            .ok_or(NotesError::NotFound)?;
        require_module(principal, Action::Write, space_id)?;
        if !allows(Some(role), Need::Write) {
            return Err(NotesError::Forbidden.into());
        }
        if prepared.parent.is_some() && parent.is_none() {
            return Err(invalid(
                "/parent",
                "invalid",
                "The parent must be a live page of the same space.",
            )
            .into());
        }
        let space = loaded.space;
        // A page belongs to its space's project (ADR-0112): a named project is checked against
        // it, and an archived project takes no new page.
        if let Some(named) = prepared.project.as_deref() {
            let named = self.create_project(cx, Some(named)).await?;
            if !crate::project_scope::same_project(Some(named), space.project_id) {
                return Err(crate::project_scope::space_other_project().into());
            }
        }
        self.project_writable(cx, space.project_id).await?;

        // The destination's effective agent policy (the parent's, else the space's) must be
        // `direct` for an agent; nothing has been written yet.
        if crate::service::is_agent(cx) {
            let destination = match &parent {
                Some(p) => effective_policy(p)?,
                None => space.default_agent_policy,
            };
            if destination != AgentPolicy::Direct {
                return Err(NotesError::NotForAgents.into());
            }
        }
        let id = Uuid::now_v7();
        if let Some(request) = request {
            // Written in this transaction, so the page and its key commit together. A concurrent
            // duplicate waits on the key's unique index and then finds this row.
            let inserted = sqlx::query(
                "INSERT INTO notes.create_request
                     (actor_key, idempotency_key, note_id, request_hash, created_at)
                 VALUES ($1, $2, $3, sha256(convert_to($4, 'UTF8')), $5)
                 ON CONFLICT (actor_key, idempotency_key) DO NOTHING",
            )
            .bind(&request.actor_key)
            .bind(&request.key)
            .bind(id)
            .bind(&request.json)
            .bind(cx.now())
            .execute(&mut **tx)
            .await?
            .rows_affected();
            if inserted == 0 {
                let (note_id, same): (Uuid, bool) = sqlx::query_as(
                    "SELECT note_id, request_hash = sha256(convert_to($3, 'UTF8'))
                       FROM notes.create_request WHERE actor_key = $1 AND idempotency_key = $2",
                )
                .bind(&request.actor_key)
                .bind(&request.key)
                .bind(&request.json)
                .fetch_one(&mut **tx)
                .await?;
                if !same {
                    return Err(NotesError::IdempotencyKeyReused.into());
                }
                let original = page_sql::load(tx, principal, Which::Id(note_id), Life::Live, false)
                    .await?
                    .ok_or(NotesError::NotFound)?;
                return self.present(tx, principal, &original).await;
            }
        }
        let group = Group {
            space: space_id,
            parent: parent.as_ref().map(|p| p.row.id),
        };
        let rank = if let Some(which) = prepared.after {
            let anchor = page_sql::read_sibling(tx, principal, which, group, id)
                .await?
                .ok_or_else(|| bad_anchor("/after"))?;
            page_sql::rank_after_anchor(tx, group, None, &anchor.rank).await?
        } else if let Some(which) = prepared.before {
            let anchor = page_sql::read_sibling(tx, principal, which, group, id)
                .await?
                .ok_or_else(|| bad_anchor("/before"))?;
            page_sql::rank_before_anchor(tx, group, None, &anchor.rank).await?
        } else {
            page_sql::last_rank(tx, group, None).await?
        };

        // Targets are resolved for the caller before any row is written: unknown and unreadable
        // look the same.
        let mut targets = Vec::new();
        for reference in &prepared.attach_to {
            let target = self
                .resolve_target(tx, principal, reference, "/attach_to")
                .await?;
            if !targets.iter().any(|(id, _)| *id == target.0) {
                targets.push(target);
            }
        }

        // A sub-page comes with the page it is under: the people the parent is shared with have it.
        let (visibility, mut acl_principals) = page_acl(&space);
        if let Some(parent) = &parent {
            acl_principals.clone_from(&parent.row.acl_principals);
        }
        let graph_acl = Acl {
            visibility: wrapt_authz::Visibility::parse(visibility)
                .ok_or_else(|| unavailable("a page visibility"))?,
            principals: acl_principals.clone(),
            data_class: None,
        };
        let key = self
            .deps
            .graph
            .register_entity_in_project(
                tx,
                NewEntity {
                    id,
                    prefix: PREFIX,
                    title: prepared.title.clone(),
                    chip_state: None,
                    acl: graph_acl,
                },
                space.project_id,
            )
            .await?;
        let number = i64::try_from(key.number()).map_err(unavailable)?;
        let stamp = self.stamp(cx)?;
        page_sql::insert(
            tx,
            &NewNote {
                id,
                number,
                visibility,
                acl_principals: &acl_principals,
                space_id,
                parent_id: group.parent,
                rank: &rank,
                title: &prepared.title,
                icon: prepared.icon.as_deref(),
                owner_id: stamp.by,
                project_id: space.project_id,
            },
            &stamp,
        )
        .await?;
        // The first document update and the projection, in this transaction (plan D4).
        let seq =
            page_sql::insert_first_update(tx, id, &prepared.update, stamp.by, stamp.at).await?;
        let projected = projection::write(tx, id, seq, &prepared.node, stamp.at).await?;
        self.sync_refs(tx, id, &projected).await?;

        // The creator was authorized above; the page is read back as the creator. A session whose
        // cached principal does not hold a just-created space yet gets the space's id here, so it
        // still gets its page; somebody who has the parent through a share gets nothing more, and
        // so learns neither the space's name nor the pages above.
        let viewer = if in_space.is_some() {
            principal.clone().with_groups([space_id])
        } else {
            principal.clone()
        };
        let row = page_sql::load(tx, &viewer, Which::Id(id), Life::Live, false)
            .await?
            .ok_or_else(|| unavailable("a page vanished inside its transaction"))?;
        let created_by_agent = self
            .author
            .as_ref()
            .is_some_and(|a| a.kind() == ActorKind::Agent)
            || crate::service::is_agent(cx);
        let payload = NoteCreatedV1 {
            number,
            title: row.row.title.clone(),
            space_id,
            parent: row.parent_number.map(|n| format!("{PREFIX}-{n}")),
            created_by_agent,
        };
        self.emit_note(
            tx,
            NOTE_CREATED,
            &row.row,
            space.kind,
            &payload,
            row_acl(&row.row)?,
            client_key,
        )
        .await?;
        if !targets.is_empty() {
            self.link_targets(tx, cx, &row, targets, true, client_key)
                .await?;
        }
        // The link in the parent's body (plan H5): a job appends the `childPage` block, so the
        // parent's live document is changed by its leader, not by this transaction.
        if let Some(parent) = &parent {
            crate::child_block::enqueue(&self.deps.jobs, tx, parent.row.id, id)
                .await
                .map_err(unavailable)?;
        }
        let loaded = page_sql::load(tx, &viewer, Which::Id(id), Life::Live, false)
            .await?
            .ok_or_else(|| unavailable("a page vanished inside its transaction"))?;
        self.present(tx, &viewer, &loaded).await
    }

    /// Mirrors what the projected document references (plan D11): the entity references as
    /// `mentions` links and the `@handles` as user mentions of the field `body`. The links derive
    /// from the document, so they are written with system access; graph visibility still hides a
    /// restricted target, and the Inbox drops a mention of someone who cannot read the page.
    pub(crate) async fn sync_refs(
        &self,
        tx: &mut Tx,
        note: Uuid,
        projected: &wrapt_doc_format::Projection,
    ) -> Result<(), Failure> {
        let refs: Vec<Ref> = projected
            .refs
            .entity_refs
            .iter()
            .filter_map(|r| r.parse().ok())
            .collect();
        self.deps
            .graph
            .sync_mentions(tx, Access::System, note, "body", &refs)
            .await?;
        let handles: Vec<&str> = projected.refs.handles.iter().map(String::as_str).collect();
        let mut users: Vec<UserId> = self
            .deps
            .identity
            .users_by_handle(&handles)
            .await
            .map_err(unavailable)?
            .into_values()
            .collect();
        users.sort_unstable();
        users.dedup();
        self.deps
            .graph
            .sync_user_mentions(tx, note, "body", &users)
            .await?;
        Ok(())
    }

    /// Resolves an attach target for the viewer: a live entity the viewer can read, as
    /// `(id, canonical ref)`. Everything else is the same `422`.
    pub(crate) async fn resolve_target(
        &self,
        tx: &mut Tx,
        principal: &Principal,
        reference: &str,
        pointer: &str,
    ) -> Result<(Uuid, String), Failure> {
        let parsed: Ref = reference.parse().map_err(|_| bad_target(pointer))?;
        let resolution = self.deps.graph.resolve_one(tx, principal, &parsed).await?;
        match (resolution.state, resolution.id, resolution.canonical_ref) {
            (
                ResolveState::Active | ResolveState::Archived | ResolveState::Merged,
                Some(id),
                Some(canonical),
            ) => Ok((id, canonical.to_string())),
            _ => Err(bad_target(pointer).into()),
        }
    }

    /// Creates `attached` links from a page to resolved targets and emits one event per new link.
    async fn link_targets(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        loaded: &Loaded,
        targets: Vec<(Uuid, String)>,
        system: bool,
        client_key: Option<&str>,
    ) -> Result<bool, Failure> {
        let principal = cx.principal();
        let ids: Vec<Uuid> = targets.iter().map(|(id, _)| *id).collect();
        // Targets were resolved for the caller; a page created a moment ago is linked with
        // system access (the caller's cached principal may not hold its space yet).
        let acls = self.deps.graph.entity_acl(tx, principal, &ids).await?;
        let mut changed = false;
        for (target, canonical) in targets {
            let created = self
                .deps
                .graph
                .link(
                    tx,
                    if system {
                        Access::System
                    } else {
                        Access::Viewer(principal)
                    },
                    NewLink {
                        from: loaded.row.id,
                        to: target,
                        kind: "attached".to_owned(),
                        source: LinkSource::User,
                        anchor: None,
                    },
                )
                .await
                .map_err(|e| match e {
                    wrapt_graph::GraphError::NotFound
                    | wrapt_graph::GraphError::Invalid(_)
                    | wrapt_graph::GraphError::InvalidState(_) => {
                        Failure::Error(bad_target("/target"))
                    }
                    other => other.into(),
                })?;
            if !created {
                continue;
            }
            changed = true;
            let target_acl = acls
                .get(&target)
                .map(wrapt_graph::EntityAcl::snapshot)
                .ok_or_else(|| bad_target("/target"))?;
            let acl = AclSnapshot::conjunction(&row_acl(&loaded.row)?, &target_acl);
            self.emit_note(
                tx,
                NOTE_ATTACHED,
                &loaded.row,
                loaded.space.kind,
                &NoteAttachmentV1 {
                    target: canonical,
                    target_id: Some(target),
                },
                acl,
                client_key,
            )
            .await?;
        }
        Ok(changed)
    }

    /// Changes a page's title, icon or agent policy (plan D16).
    #[tracing::instrument(skip_all)]
    pub(crate) async fn page_update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: NotePatch,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<Done, Failure> {
        self.begin_mutation(cx)?;
        let which = parse_key(key).ok_or(NotesError::NotFound)?;
        let title = patch
            .title
            .as_deref()
            .map(check_title)
            .transpose()?
            .map(str::to_owned);
        let icon = patch
            .icon
            .as_ref()
            .map(|i| {
                i.as_deref()
                    .map(check_icon)
                    .transpose()
                    .map(|i| i.map(str::to_owned))
            })
            .transpose()?;
        let (service, caller) = (self.clone(), cx.clone());
        let client_key = client_key.map(str::to_owned);
        retry_tx(
            &self.deps.db,
            SCHEMA,
            cx,
            &RetryPolicy::default(),
            move |tx| {
                let (service, cx, title, icon, client_key) = (
                    service.clone(),
                    caller.clone(),
                    title.clone(),
                    icon.clone(),
                    client_key.clone(),
                );
                Box::pin(async move {
                    service
                        .update_in(
                            tx,
                            &cx,
                            which,
                            (title, icon, patch.agent_policy),
                            expected,
                            client_key.as_deref(),
                        )
                        .await
                })
            },
        )
        .await
    }

    async fn update_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        patch: (
            Option<String>,
            Option<Option<String>>,
            Option<Option<AgentPolicy>>,
        ),
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<Done, Failure> {
        let (title, icon, policy) = patch;
        let principal = cx.principal();
        let loaded = page_sql::load(tx, principal, which, Life::Live, true)
            .await?
            .ok_or(NotesError::NotFound)?;
        write_role(principal, &loaded)?;
        self.project_writable(cx, loaded.row.project_id).await?;
        if let Some(expected) = expected.filter(|e| *e != loaded.row.version) {
            let done = self.present(tx, principal, &loaded).await?;
            return Err(Failure::StaleNote {
                expected,
                current: Box::new(done.note),
                resources: done.resources,
            });
        }
        let row = &loaded.row;
        let mut changes: BTreeMap<String, wrapt_notes_api::FieldChange> = BTreeMap::new();
        let mut write = MetaChanges {
            title: None,
            icon: None,
            agent_policy: None,
        };
        if let Some(t) = title.as_deref().filter(|t| *t != row.title) {
            changes.insert(
                "title".to_owned(),
                wrapt_notes_api::FieldChange {
                    from: Some(row.title.clone()),
                    to: Some(t.to_owned()),
                },
            );
            write.title = Some(t);
        }
        if let Some(i) = icon.as_ref().filter(|i| **i != row.icon) {
            changes.insert(
                "icon".to_owned(),
                wrapt_notes_api::FieldChange {
                    from: row.icon.clone(),
                    to: i.clone(),
                },
            );
            write.icon = Some(i.as_deref());
        }
        if let Some(p) =
            policy.filter(|p| p.map(AgentPolicy::as_str) != row.agent_policy.as_deref())
        {
            // Setting the page's agent policy is a space admin's or the page owner's call. The
            // owner of a sub-page in somebody else's space has no say there.
            match space_role(principal, &loaded.space) {
                Some(SpaceRole::Admin) => {}
                Some(_) if row.owner_id == principal.user_id.as_uuid() => {}
                _ => return Err(NotesError::Forbidden.into()),
            }
            changes.insert(
                "agent_policy".to_owned(),
                wrapt_notes_api::FieldChange {
                    from: row.agent_policy.clone(),
                    to: p.map(|p| p.as_str().to_owned()),
                },
            );
            write.agent_policy = Some(p);
        }
        if changes.is_empty() {
            return self.present(tx, principal, &loaded).await;
        }
        let stamp = stamp(cx)?;
        page_sql::update_meta(tx, row.id, &write, &stamp).await?;
        if write.title.is_some() {
            self.deps
                .graph
                .update_entity(
                    tx,
                    row.id,
                    EntityMetaPatch {
                        title: write.title.map(str::to_owned),
                        chip_state: None,
                        acl: None,
                    },
                )
                .await?;
        }
        let after = page_sql::load(tx, principal, which, Life::Live, false)
            .await?
            .ok_or_else(|| unavailable("a page vanished inside its transaction"))?;
        let acl = row_acl(&after.row)?;
        self.emit_note(
            tx,
            NOTE_UPDATED,
            &after.row,
            after.space.kind,
            &NoteUpdatedV1 {
                changes: changes.clone(),
            },
            acl.clone(),
            client_key,
        )
        .await?;
        if let Some(change) = changes.get("title") {
            self.emit_note(
                tx,
                NOTE_RENAMED,
                &after.row,
                after.space.kind,
                &NoteRenamedV1 {
                    from: change.from.clone().unwrap_or_default(),
                    to: change.to.clone().unwrap_or_default(),
                },
                acl,
                client_key,
            )
            .await?;
        }
        self.present(tx, principal, &after).await
    }

    /// The live pages of a space the caller can read, as a tree (parent, then rank).
    #[tracing::instrument(skip_all, fields(space = %space))]
    pub(crate) async fn page_tree(&self, cx: &Ctx, space: Uuid) -> Result<Vec<TreeNode>, Failure> {
        self.page_tree_in(cx, space, None).await
    }

    /// [`page_tree`](Self::page_tree) for `?project=`: a space that is not in the named project
    /// is the same `404` as a missing one.
    pub(crate) async fn page_tree_in(
        &self,
        cx: &Ctx,
        space: Uuid,
        project: Option<&str>,
    ) -> Result<Vec<TreeNode>, Failure> {
        self.enabled(cx)?;
        let principal = cx.principal();
        require_module(principal, Action::Read, space)?;
        // A tree is keyed by its space: no parameter checks nothing about the project.
        let named = if project.is_none() {
            None
        } else {
            self.list_project(cx, project).await?
        };
        let mut tx = self.begin(cx).await?;
        let loaded = repo::read_space(&mut tx, principal.user_id.as_uuid(), space, false)
            .await?
            .ok_or(NotesError::NotFound)?;
        let space_role = role_in(principal, &loaded).ok_or(NotesError::NotFound)?;
        if named.is_some_and(|id| {
            !crate::project_scope::same_project(Some(id), loaded.space.project_id)
        }) {
            return Err(NotesError::NotFound.into());
        }
        let nodes = Self::tree_nodes(&mut tx, principal, (space, None), Some(space_role)).await?;
        tx.rollback().await.map_err(unavailable)?;
        Ok(nodes)
    }

    /// The live pages directly under the page `key` that the caller can read, in rank order, with
    /// the page's id. It asks for the page only, so it also answers somebody who has the page
    /// through a share and no role in its space (NTS-FR-91).
    pub(crate) async fn page_children(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<(Uuid, Vec<TreeNode>), Failure> {
        self.enabled(cx)?;
        let which = parse_key(key).ok_or(NotesError::NotFound)?;
        let principal = cx.principal();
        let mut tx = self.begin(cx).await?;
        let loaded = page_sql::load(&mut tx, principal, which, Life::Live, false)
            .await?
            .ok_or(NotesError::NotFound)?;
        read_role(principal, &loaded)?;
        let (page, space) = (loaded.row.id, loaded.row.space_id);
        let role = space_role(principal, &loaded.space);
        let nodes = Self::tree_nodes(&mut tx, principal, (space, Some(page)), role).await?;
        tx.rollback().await.map_err(unavailable)?;
        Ok((page, nodes))
    }

    /// The live pages of a space that the caller can read, or only those directly under `parent`.
    /// The caller of this function has checked the space or the page.
    async fn tree_nodes(
        tx: &mut Tx,
        principal: &Principal,
        (space, parent): (Uuid, Option<Uuid>),
        space_role: Option<SpaceRole>,
    ) -> Result<Vec<TreeNode>, Failure> {
        // The parent key only when the caller can read the parent.
        // Child counts come from one grouped read of the space (PF-17), not a count per row; the
        // order is that of the `note_sibling_rank` index.
        let mut q = sqlx::QueryBuilder::<sqlx::Postgres>::new(
            "WITH counts AS (
                 SELECT c.parent_id, count(*) AS child_count FROM notes.note c
                  WHERE c.space_id = ",
        );
        q.push_bind(space)
            .push(" AND c.parent_id IS NOT NULL AND c.deleted_at IS NULL AND ");
        page_sql::visible(&mut q, principal, "c")?;
        q.push(
            " GROUP BY c.parent_id)
             SELECT n.id, n.number, n.title, n.icon, CASE WHEN ",
        );
        page_sql::visible(&mut q, principal, "pn")?;
        q.push(
            " THEN pn.number END AS parent_number, n.rank,
                    COALESCE(k.child_count, 0) AS child_count,
                    EXISTS (SELECT 1 FROM notes.page_share ps WHERE ps.note_id = n.id) AS shared, ",
        )
        .push(page_sql::SHARE_ROLE_HEAD)
        .push_bind(principal.user_id.as_uuid())
        .push(page_sql::SHARE_ROLE_TAIL)
        .push(
            " AS share_role
             FROM notes.note n LEFT JOIN notes.note pn ON pn.id = n.parent_id
                  LEFT JOIN counts k ON k.parent_id = n.id
             WHERE n.space_id = ",
        )
        .push_bind(space);
        if let Some(parent) = parent {
            q.push(" AND n.parent_id = ").push_bind(parent);
        }
        q.push(" AND n.deleted_at IS NULL AND ");
        page_sql::visible(&mut q, principal, "n")?;
        q.push(
            " ORDER BY COALESCE(n.parent_id, '00000000-0000-0000-0000-000000000000'::uuid), n.rank, n.id",
        );
        let rows = q.build().fetch_all(&mut **tx).await?;
        rows.iter()
            .map(|row| {
                let parent: Option<i64> = row.try_get("parent_number")?;
                let share: Option<String> = row.try_get("share_role")?;
                let share = share.as_deref().and_then(SpaceRole::parse);
                Ok(TreeNode {
                    id: NoteId::from_uuid(row.try_get("id")?),
                    key: format!("{PREFIX}-{}", row.try_get::<i64, _>("number")?),
                    title: row.try_get("title")?,
                    icon: row.try_get("icon")?,
                    parent: parent.map(|n| format!("{PREFIX}-{n}")),
                    rank: row.try_get("rank")?,
                    child_count: row.try_get("child_count")?,
                    shared: row.try_get("shared")?,
                    role: space_role.max(share).unwrap_or(SpaceRole::Viewer),
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()
            .map_err(Failure::from)
    }

    /// Live pages the caller can read that changed at or after `q.since`, newest change first.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn page_changes(
        &self,
        cx: &Ctx,
        q: ChangedSince,
    ) -> Result<Vec<NoteChange>, Failure> {
        self.enabled(cx)?;
        let principal = cx.principal();
        require_module(principal, Action::Read, Uuid::nil())?;
        if q.limit == 0 || q.limit > CHANGED_SINCE_MAX {
            return Err(
                invalid("/limit", "invalid", "The limit must be between 1 and 200.").into(),
            );
        }
        let mut tx = self.begin(cx).await?;
        let mut sql = sqlx::QueryBuilder::<sqlx::Postgres>::new(
            "SELECT n.number, n.title, n.space_id, n.visibility, n.data_class, n.created_at, \
             n.updated_at FROM notes.note n \
             WHERE n.deleted_at IS NULL AND n.archived_at IS NULL AND n.updated_at >= ",
        );
        sql.push_bind(q.since).push(" AND ");
        page_sql::visible(&mut sql, principal, "n")?;
        sql.push(" ORDER BY n.updated_at DESC, n.id DESC LIMIT ")
            .push_bind(i64::from(q.limit));
        let rows = sql.build().fetch_all(&mut *tx).await?;
        tx.rollback().await.map_err(unavailable)?;
        rows.iter()
            .map(|row| {
                let visibility: String = row.try_get("visibility")?;
                Ok(NoteChange {
                    key: format!("{PREFIX}-{}", row.try_get::<i64, _>("number")?),
                    title: row.try_get("title")?,
                    space_id: SpaceId::from_uuid(row.try_get("space_id")?),
                    visibility: if visibility == "org" {
                        NoteVisibility::Org
                    } else {
                        NoteVisibility::Restricted
                    },
                    data_class: row.try_get("data_class")?,
                    created_at: row.try_get("created_at")?,
                    updated_at: row.try_get("updated_at")?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()
            .map_err(Failure::from)
    }

    /// Attaches a page to an entity (idempotent).
    #[tracing::instrument(skip_all)]
    pub(crate) async fn page_attach(
        &self,
        cx: &Ctx,
        key: &str,
        input: AttachNote,
        attach: bool,
        client_key: Option<&str>,
    ) -> Result<Done, Failure> {
        self.enabled(cx)?;
        let which = parse_key(key).ok_or(NotesError::NotFound)?;
        let (service, caller) = (self.clone(), cx.clone());
        let client_key = client_key.map(str::to_owned);
        retry_tx(
            &self.deps.db,
            SCHEMA,
            cx,
            &RetryPolicy::default(),
            move |tx| {
                let (service, cx, input, client_key) = (
                    service.clone(),
                    caller.clone(),
                    input.clone(),
                    client_key.clone(),
                );
                Box::pin(async move {
                    service
                        .attach_in(tx, &cx, which, &input, attach, client_key.as_deref())
                        .await
                })
            },
        )
        .await
    }

    pub(crate) async fn attach_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        input: &AttachNote,
        attach: bool,
        client_key: Option<&str>,
    ) -> Result<Done, Failure> {
        let principal = cx.principal();
        let loaded = page_sql::load(tx, principal, which, Life::Live, true)
            .await?
            .ok_or(NotesError::NotFound)?;
        write_role(principal, &loaded)?;
        self.project_writable(cx, loaded.row.project_id).await?;
        if self.author.is_none() && crate::service::is_agent(cx) {
            self.direct_agent_write(cx, effective_policy(&loaded)?)?;
        }
        let (target, canonical) = self
            .resolve_target(tx, principal, &input.target, "/target")
            .await?;
        if attach {
            let changed = self
                .link_targets(
                    tx,
                    cx,
                    &loaded,
                    vec![(target, canonical)],
                    false,
                    client_key,
                )
                .await?;
            if changed {
                return self.touched(tx, cx, &loaded).await;
            }
        } else {
            let removed = self
                .deps
                .graph
                .unlink(
                    tx,
                    Access::Viewer(principal),
                    LinkKey {
                        from: loaded.row.id,
                        to: target,
                        kind: "attached".to_owned(),
                        source: LinkSource::User,
                        anchor: None,
                    },
                )
                .await
                .map_err(|e| match e {
                    wrapt_graph::GraphError::NotFound => Failure::Error(bad_target("/target")),
                    other => other.into(),
                })?;
            if removed {
                let acls = self.deps.graph.entity_acl(tx, principal, &[target]).await?;
                let target_acl = acls
                    .get(&target)
                    .map(wrapt_graph::EntityAcl::snapshot)
                    .ok_or_else(|| bad_target("/target"))?;
                let after = self.touch_row(tx, cx, &loaded).await?;
                self.emit_note(
                    tx,
                    NOTE_DETACHED,
                    &after.row,
                    after.space.kind,
                    &NoteAttachmentV1 {
                        target: canonical,
                        target_id: Some(target),
                    },
                    AclSnapshot::conjunction(&row_acl(&after.row)?, &target_acl),
                    client_key,
                )
                .await?;
                return self.present(tx, principal, &after).await;
            }
        }
        self.present(tx, principal, &loaded).await
    }

    /// Bumps the version of a locked page and reads it again.
    async fn touch_row(&self, tx: &mut Tx, cx: &Ctx, loaded: &Loaded) -> Result<Loaded, Failure> {
        page_sql::touch(tx, loaded.row.id, &self.stamp(cx)?).await?;
        page_sql::load(
            tx,
            cx.principal(),
            Which::Id(loaded.row.id),
            Life::Live,
            false,
        )
        .await?
        .ok_or_else(|| unavailable("a page vanished inside its transaction").into())
    }

    async fn touched(&self, tx: &mut Tx, cx: &Ctx, loaded: &Loaded) -> Result<Done, Failure> {
        let after = self.touch_row(tx, cx, loaded).await?;
        self.present(tx, cx.principal(), &after).await
    }

    /// The readable live pages attached to `reference` (contract C9).
    #[tracing::instrument(skip_all)]
    pub(crate) async fn page_list_attached(
        &self,
        cx: &Ctx,
        reference: &str,
    ) -> Result<Vec<Done>, Failure> {
        self.enabled(cx)?;
        let principal = cx.principal();
        let Ok(parsed) = reference.parse::<Ref>() else {
            return Ok(Vec::new());
        };
        let mut tx = self.begin(cx).await?;
        let resolution = self
            .deps
            .graph
            .resolve_one(&mut tx, principal, &parsed)
            .await?;
        let Some(target) = resolution.id.filter(|_| {
            matches!(
                resolution.state,
                ResolveState::Active | ResolveState::Archived
            )
        }) else {
            return Ok(Vec::new());
        };
        let page = self
            .deps
            .graph
            .links(
                &mut tx,
                principal,
                target,
                &LinksQuery {
                    direction: LinkDirection::In,
                    kind: Some("attached".to_owned()),
                    prefix: Some(PREFIX),
                    limit: LinksQuery::MAX_LIMIT,
                    ..LinksQuery::default()
                },
            )
            .await?;
        let ids: Vec<Uuid> = page.items.iter().map(|i| i.other.id).collect();
        let loaded = page_sql::load_many(&mut tx, principal, &ids).await?;
        let readable: Vec<&Loaded> = loaded
            .iter()
            .filter(|item| page_role(principal, &item.space).is_some())
            .collect();
        let out = self.present_many(&mut tx, principal, &readable).await?;
        tx.rollback().await.map_err(unavailable)?;
        Ok(out)
    }

    /// The trashed batch roots the caller can read, newest first.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn page_trash_list(&self, cx: &Ctx) -> Result<Vec<TrashedNote>, Failure> {
        self.enabled(cx)?;
        let principal = cx.principal();
        let mut tx = self.begin(cx).await?;
        let mut q = sqlx::QueryBuilder::<sqlx::Postgres>::new(
            "SELECT n.id, n.number, n.title, n.icon, n.space_id, n.deleted_at, n.updated_by,
                    (SELECT count(*) FROM notes.note b WHERE b.trash_batch = n.trash_batch) AS pages
             FROM notes.note n
             WHERE n.deleted_at IS NOT NULL AND n.purge_claimed_at IS NULL
               AND (n.parent_id IS NULL OR NOT EXISTS (
                     SELECT 1 FROM notes.note p
                      WHERE p.id = n.parent_id AND p.trash_batch = n.trash_batch))
               AND ",
        );
        page_sql::visible(&mut q, principal, "n")?;
        q.push(" ORDER BY n.deleted_at DESC, n.id LIMIT 500");
        let rows = q.build().fetch_all(&mut *tx).await?;
        tx.rollback().await.map_err(unavailable)?;
        rows.iter()
            .map(|row| {
                Ok(TrashedNote {
                    id: NoteId::from_uuid(row.try_get("id")?),
                    key: format!("{PREFIX}-{}", row.try_get::<i64, _>("number")?),
                    title: row.try_get("title")?,
                    icon: row.try_get("icon")?,
                    space_id: SpaceId::from_uuid(row.try_get("space_id")?),
                    deleted_at: row.try_get("deleted_at")?,
                    deleted_by: UserId::from_uuid(row.try_get("updated_by")?),
                    pages: row.try_get("pages")?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()
            .map_err(Failure::from)
    }
}

pub(crate) fn bad_anchor(pointer: &str) -> NotesError {
    invalid(
        pointer,
        "invalid",
        "The anchor must be another live page of the same parent you can read.",
    )
}

/// The outbox draft of a page's event: the subject carries the row's version, the facets its
/// space and the space's kind.
pub(crate) fn note_draft(
    event_type: &str,
    row: &NoteRow,
    kind: SpaceKind,
    payload: &impl Serialize,
    acl: AclSnapshot,
    client_key: Option<&str>,
) -> Result<EventDraft, Failure> {
    draft_of(
        event_type,
        row,
        kind,
        Some(row.version),
        payload,
        acl,
        client_key,
    )
}

/// [`note_draft`] for a change that is not an edit and leaves the version alone. A client skips a
/// change whose version it already has; without one it reads the page again.
pub(crate) fn unversioned_draft(
    event_type: &str,
    row: &NoteRow,
    kind: SpaceKind,
    payload: &impl Serialize,
    acl: AclSnapshot,
    client_key: Option<&str>,
) -> Result<EventDraft, Failure> {
    draft_of(event_type, row, kind, None, payload, acl, client_key)
}

fn draft_of(
    event_type: &str,
    row: &NoteRow,
    kind: SpaceKind,
    version: Option<Version>,
    payload: &impl Serialize,
    acl: AclSnapshot,
    client_key: Option<&str>,
) -> Result<EventDraft, Failure> {
    let reference: Ref = row.key().parse().map_err(unavailable)?;
    let subject = Subject {
        reference,
        id: row.id,
        version,
    };
    let mut facets = Map::new();
    facets.insert(
        "space_id".to_owned(),
        Value::String(row.space_id.to_string()),
    );
    facets.insert(
        "space_kind".to_owned(),
        Value::String(kind.as_str().to_owned()),
    );
    let mut draft = EventDraft::new(event_type, subject, payload, acl)
        .map_err(unavailable)?
        .facets(facets);
    if let Some(key) = client_key {
        draft = draft.client_key(key);
    }
    Ok(draft)
}
