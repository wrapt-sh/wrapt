//! Boards: create, read, list, patch, star, last opened, duplicate, archive, trash and restore
//! (plan BD1b task 4). Every ACL-changing write goes through [`Service::publish_acl`], so the
//! graph mirror and `boards.board.shared` commit with it.

use serde_json::{Value, json};
use sqlx::{Postgres, QueryBuilder, Row};
use uuid::Uuid;
use wrapt_authz::{
    Action, ModuleTerm, Visible, effective_classes, visibility_predicate_in_project,
};
use wrapt_boards_api::{
    AgentPolicy, BoardArchivedV1, BoardCreatedV1, BoardDeletedV1, BoardFilter, BoardId,
    BoardMovedV1, BoardPage, BoardPatch, BoardRecord, BoardRenamedV1, BoardRestoredV1, BoardRole,
    BoardSort, BoardVisibility, BoardsError, CreateBoard, DuplicateBoard, FolderFilter, ListBoards,
    MAX_DESCRIPTION, MAX_TITLE, MODULE, PREFIX, TRASH_DAYS,
};
use wrapt_core::principal::{DataClass, Role};
use wrapt_core::time::Timestamp;
use wrapt_core::{Ctx, FieldError, Version};
use wrapt_db::{Tx, fragment};
use wrapt_graph::{EntityMetaPatch, NewEntity};

use crate::docs::ItemOp;
use crate::events::{
    BOARD_ARCHIVED, BOARD_CREATED, BOARD_DELETED, BOARD_MOVED, BOARD_RENAMED, BOARD_RESTORED,
};
use crate::repo::{self, BoardRow, NewBoard, Stamp, Which, parse_key};
use crate::roles::{Access, effective_role};
use crate::service::{Failure, Loaded, Service, me, require_module, stamp, unavailable, user};

fn invalid(pointer: &str, code: &str, message: &str) -> BoardsError {
    BoardsError::Invalid(vec![FieldError::new(pointer, code, message)])
}

pub(crate) fn check_title(title: &str) -> Result<&str, BoardsError> {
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

pub(crate) fn check_description(description: &str) -> Result<(), BoardsError> {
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

/// A class name from the wire as a [`DataClass`].
fn check_class(name: &str) -> Result<DataClass, BoardsError> {
    name.parse::<DataClass>()
        .map_err(|_| invalid("/data_class", "invalid", "Unknown data class."))
}

/// The board as the API returns it for `me` with their effective `role`.
pub(crate) fn to_board(row: &BoardRow, role: Option<BoardRole>, me: Uuid) -> BoardRecord {
    let last_opened_at = row
        .last_opened
        .get(me.to_string())
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<Timestamp>().ok());
    BoardRecord {
        id: BoardId::from_uuid(row.id),
        key: row.key(),
        reference: row.key(),
        version: row.version,
        title: row.title.clone(),
        description: row.description.clone(),
        owner_id: user(row.owner_id),
        visibility: row.visibility,
        org_role: row.org_role,
        agent_policy: row.agent_policy,
        data_class: row.data_class.clone(),
        is_template: row.is_template,
        template_scope: row.template_scope.clone(),
        template_category: row.template_category.clone(),
        source: row.source.clone(),
        thumbnail_file_id: row.thumbnail_file_id,
        folder_id: row.folder_id,
        item_count: row.item_count,
        my_role: role,
        starred: row.starred_by.contains(&me),
        last_opened_at,
        created_at: row.created_at,
        created_by: user(row.created_by),
        updated_at: row.updated_at,
        updated_by: user(row.updated_by),
        archived_at: row.archived_at,
        deleted_at: row.deleted_at,
        project_id: Some(
            row.project_id
                .unwrap_or(wrapt_projects_api::DEFAULT_PROJECT_ID),
        ),
    }
}

fn which_of(key: &str) -> Result<Which, BoardsError> {
    parse_key(key).ok_or(BoardsError::NotFound)
}

/// What a new board is made of.
pub(crate) struct Spec<'a> {
    pub(crate) title: &'a str,
    pub(crate) description: &'a str,
    pub(crate) visibility: BoardVisibility,
    pub(crate) org_role: BoardRole,
    pub(crate) agent_policy: AgentPolicy,
    pub(crate) data_class: Option<&'a str>,
    pub(crate) source: Option<Value>,
    pub(crate) item_count: i32,
    /// Member rows besides the owner's.
    pub(crate) members: Vec<(Uuid, BoardRole)>,
    /// `(scope, category, kind)` when the board is a company template.
    pub(crate) template: Option<(&'a str, &'a str, &'a str)>,
    /// The platform project the board is created in (ADR-0112).
    pub(crate) project_id: Uuid,
}

const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 200;

/// What a list cursor remembers (ADR-0004): the last row's sort value (as the database prints
/// it, so timestamps keep their precision), its id, and the query it belongs to. The query is
/// the filter, sort, search text and caller; the page size is not part of it. Cursors are not
/// signed: the visibility predicate always applies, so a forged one can only move the start.
#[derive(serde::Serialize, serde::Deserialize)]
struct Cursor {
    v: String,
    id: Uuid,
    q: Value,
}

fn list_binding(query: &ListBoards, caller: Uuid) -> Value {
    json!({
        "filter": query.filter,
        "sort": query.sort,
        "q": query.q.as_deref().map(str::trim).filter(|t| !t.is_empty()),
        "folder": query.folder.map(FolderFilter::as_text),
        "project": query.project.as_deref().map(str::trim).filter(|t| !t.is_empty()),
        "caller": caller,
    })
}

fn encode_cursor(cursor: &Cursor) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(cursor).unwrap_or_default())
}

/// A cursor from another query or caller, or one this service did not issue, is `400
/// cursor_mismatch`.
fn decode_cursor(raw: &str, bound: &Value) -> Result<Cursor, BoardsError> {
    use base64::Engine as _;
    let cursor: Cursor = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(raw)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or(BoardsError::CursorMismatch)?;
    if &cursor.q == bound {
        Ok(cursor)
    } else {
        Err(BoardsError::CursorMismatch)
    }
}

/// The SQL expression a sort orders by (the caller's id is bound for `opened`).
fn push_sort_key(q: &mut QueryBuilder<Postgres>, sort: BoardSort, me: Uuid) {
    match sort {
        BoardSort::Opened => {
            q.push("COALESCE((b.last_opened ->> ")
                .push_bind(me.to_string())
                .push(")::timestamptz, b.updated_at)");
        }
        BoardSort::Edited => {
            q.push("b.updated_at");
        }
        BoardSort::Created => {
            q.push("b.created_at");
        }
        BoardSort::Title => {
            q.push("lower(b.title)");
        }
    }
}

impl Service {
    /// Registers the graph entity, inserts the board with its owner row and members, and emits
    /// `boards.board.created` and `boards.board.shared`, all in `tx`.
    pub(crate) async fn insert_new(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        spec: &Spec<'_>,
        client_key: Option<&str>,
    ) -> Result<BoardRow, Failure> {
        self.insert_new_as(tx, cx, spec, client_key, me(cx), cx.actor())
            .await
    }

    /// [`Self::insert_new`] for a board that belongs to `owner` and is created by `actor` (an
    /// approved proposal creates the board of the agent's person, not the reviewer's).
    pub(crate) async fn insert_new_as(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        spec: &Spec<'_>,
        client_key: Option<&str>,
        owner: Uuid,
        actor: &wrapt_core::actor::Actor,
    ) -> Result<BoardRow, Failure> {
        let stamp = Stamp {
            at: cx.now(),
            by: owner,
            via: serde_json::to_value(actor).map_err(unavailable)?,
        };
        let id = Uuid::now_v7();
        let mut principals: Vec<Uuid> = std::iter::once(owner)
            .chain(spec.members.iter().map(|(p, _)| *p))
            .collect();
        principals.sort_unstable();
        principals.dedup();
        let classes = spec
            .data_class
            .and_then(|c| c.parse::<DataClass>().ok())
            .into_iter()
            .collect::<wrapt_core::principal::DataClassSet>();
        let key = self
            .deps
            .graph
            .register_entity_with_classes_in_project(
                tx,
                NewEntity {
                    id,
                    prefix: PREFIX,
                    title: spec.title.to_owned(),
                    chip_state: None,
                    acl: wrapt_graph::Acl {
                        visibility: match spec.visibility {
                            BoardVisibility::Org => wrapt_authz::Visibility::Org,
                            BoardVisibility::Restricted => wrapt_authz::Visibility::Restricted,
                        },
                        principals: principals.clone(),
                        data_class: classes.iter().next(),
                    },
                },
                classes,
                Some(spec.project_id),
            )
            .await?;
        let number = i64::try_from(key.number()).map_err(unavailable)?;
        repo::insert_board(
            tx,
            &NewBoard {
                id,
                number,
                title: spec.title,
                description: spec.description,
                owner_id: owner,
                visibility: spec.visibility,
                acl_principals: &principals,
                data_class: spec.data_class,
                org_role: spec.org_role,
                agent_policy: spec.agent_policy,
                source: spec.source.as_ref(),
                item_count: spec.item_count,
                template: spec.template,
                project_id: spec.project_id,
            },
            &stamp,
        )
        .await?;
        repo::insert_member(tx, id, owner, BoardRole::Owner, &stamp).await?;
        for (principal, role) in &spec.members {
            repo::insert_member(tx, id, *principal, *role, &stamp).await?;
        }
        let row = repo::find(tx, Which::Id(id), false)
            .await?
            .ok_or_else(|| unavailable("a board vanished inside its transaction"))?;
        let payload = BoardCreatedV1 {
            number,
            title: row.title.clone(),
            owner_id: owner,
            visibility: row.visibility,
            org_role: row.org_role,
            source: row
                .source
                .as_ref()
                .and_then(|s| s.get("kind"))
                .and_then(Value::as_str)
                .map(str::to_owned),
        };
        self.emit(tx, BOARD_CREATED, &row, &payload, client_key)
            .await?;
        self.publish_acl(tx, &row, "created", client_key).await?;
        Ok(row)
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn board_create(
        &self,
        cx: &Ctx,
        input: CreateBoard,
        client_key: Option<&str>,
    ) -> Result<BoardRecord, Failure> {
        self.board_create_from(cx, input, None, client_key).await
    }

    /// [`board_create`](Self::board_create) with the items already prepared (`prepared`, the
    /// demo dataset's board) instead of a template read by `input.template`.
    pub(crate) async fn board_create_from(
        &self,
        cx: &Ctx,
        input: CreateBoard,
        prepared: Option<crate::templates::Instance>,
        client_key: Option<&str>,
    ) -> Result<BoardRecord, Failure> {
        self.enabled(cx)?;
        require_module(cx.principal(), Action::Write).map_err(|e| match e {
            BoardsError::NotFound => BoardsError::Forbidden,
            other => other,
        })?;
        self.agent_grant_write(cx)?;
        // The project (ADR-0112): reachable, Boards on there, live. Before anything of the request
        // is judged, so a project the caller cannot reach is `404` whatever else is wrong.
        let project = self
            .project_for(cx.principal(), input.project.as_deref(), true)
            .await?;
        let project_id = project.project.id.as_uuid();
        // A template is read before anything is created: an unknown one creates nothing.
        let instance = match (prepared, input.template.as_deref()) {
            (Some(prepared), _) => Some(prepared),
            (None, Some(id)) => Some(self.instantiate(cx, id).await?),
            (None, None) => None,
        };
        let title = check_title(
            input
                .title
                .as_deref()
                .or_else(|| instance.as_ref().map(|i| i.title.as_str()))
                .unwrap_or("Untitled board"),
        )?;
        let description = input.description.as_deref().unwrap_or("");
        check_description(description)?;
        let org_role = input.org_role.unwrap_or(BoardRole::Editor);
        check_org_role(org_role)?;
        let items = instance.as_ref().map_or(0, |i| i.items.len());
        let mut tx = self.begin_write(cx).await?;
        let row = self
            .insert_new(
                &mut tx,
                cx,
                &Spec {
                    title,
                    description,
                    visibility: input.visibility.unwrap_or(BoardVisibility::Org),
                    org_role,
                    agent_policy: AgentPolicy::Direct,
                    data_class: instance.as_ref().and_then(|i| i.data_class.as_deref()),
                    source: instance
                        .as_ref()
                        .map(|i| json!({"kind": "template", "ref": i.reference})),
                    item_count: i32::try_from(items).unwrap_or(i32::MAX),
                    members: Vec::new(),
                    template: None,
                    project_id,
                },
                client_key,
            )
            .await?;
        tx.commit().await?;
        if let Some(instance) = instance.filter(|i| !i.items.is_empty()) {
            // One transaction through the actor: all of the template's items or none.
            let ops = instance
                .items
                .into_iter()
                .map(|i| ItemOp::Add(Box::new(i)))
                .collect();
            if let Err(error) = self.deps.docs.apply_ops_as_caller(row.id, ops, cx).await {
                tracing::error!(%error, "filling a board from a template failed; removing it");
                if let Err(purge) = self.purge_ids(&[row.id], &[], true).await {
                    tracing::error!(error = ?purge, "removing the failed board failed");
                }
                return Err(error.into());
            }
            self.project_after(row.id).await;
            let mut tx = self.begin_write(cx).await?;
            let saved = repo::find(&mut tx, Which::Id(row.id), false)
                .await?
                .unwrap_or(row);
            tx.rollback().await?;
            return Ok(to_board(&saved, Some(BoardRole::Owner), me(cx)));
        }
        Ok(to_board(&row, Some(BoardRole::Owner), me(cx)))
    }

    pub(crate) async fn board_get(&self, cx: &Ctx, key: &str) -> Result<BoardRecord, Failure> {
        self.enabled(cx)?;
        let which = which_of(key)?;
        let mut tx = self.begin(cx).await?;
        let loaded = self
            .authorize(
                &mut tx,
                cx,
                which,
                Action::Read,
                crate::roles::Need::Read,
                false,
            )
            .await?;
        tx.rollback().await?;
        live(&loaded)?;
        Ok(to_board(&loaded.row, Some(loaded.role), me(cx)))
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn board_list(
        &self,
        cx: &Ctx,
        query: ListBoards,
    ) -> Result<BoardPage, Failure> {
        self.enabled(cx)?;
        let principal = cx.principal();
        // A token without read on the module sees nothing; guests get what their rows give.
        if !wrapt_authz::module_readable(principal, MODULE) {
            return Err(BoardsError::NotFound.into());
        }
        let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
        if !(1..=MAX_LIMIT).contains(&limit) {
            return Err(invalid("/limit", "out_of_range", "The limit is 1 to 200.").into());
        }
        // The project (ADR-0112): `project=all` is every project the caller can see, absent is the
        // caller's only project (no filter while isolation is off), a named one is one project.
        let only = self
            .project_filter(principal, query.project.as_deref())
            .await?;
        let me = me(cx);
        let bound = list_binding(&query, me);
        let after = query
            .cursor
            .as_deref()
            .map(|raw| decode_cursor(raw, &bound))
            .transpose()?;
        let mut q = QueryBuilder::<Postgres>::new("SELECT ");
        q.push(repo::COLS).push(", (");
        push_sort_key(&mut q, query.sort, me);
        q.push(")::text AS sort_key FROM boards.board b WHERE ");
        fragment::push(
            &mut q,
            &visibility_predicate_in_project(
                principal,
                "b",
                Visible::Content,
                ModuleTerm::Fixed(MODULE),
                crate::scope::PROJECT_TERM,
            )
            .map_err(crate::service::denied)?,
        );
        crate::scope::push_project_filter(&mut q, "b", only);
        let live = " AND b.deleted_at IS NULL AND b.archived_at IS NULL";
        match query.filter {
            BoardFilter::All => {
                q.push(live).push(" AND NOT b.is_template");
            }
            BoardFilter::Mine => {
                q.push(live)
                    .push(" AND NOT b.is_template AND b.owner_id = ")
                    .push_bind(me);
            }
            BoardFilter::Starred => {
                q.push(live)
                    .push(" AND ")
                    .push_bind(me)
                    .push(" = ANY(b.starred_by)");
            }
            BoardFilter::Templates => {
                q.push(live).push(" AND b.is_template");
            }
            BoardFilter::Archived => {
                q.push(" AND b.deleted_at IS NULL AND b.archived_at IS NOT NULL");
            }
            BoardFilter::Trash => {
                q.push(" AND b.deleted_at IS NOT NULL AND (b.owner_id = ")
                    .push_bind(me)
                    .push(" OR (")
                    .push_bind(principal.role == Role::Admin)
                    .push(
                        " AND b.visibility = 'org') OR EXISTS (SELECT 1 FROM boards.board_member m \
                         WHERE m.board_id = b.id AND m.role = 'owner' AND m.principal = ANY(",
                    )
                    .push_bind(principal.principal_ids.clone())
                    .push(")))");
            }
        }
        match query.folder {
            None => {}
            Some(FolderFilter::Unfiled) => {
                q.push(" AND b.folder_id IS NULL");
            }
            Some(FolderFilter::In(id)) => {
                q.push(" AND b.folder_id = ").push_bind(id);
            }
        }
        if let Some(text) = query.q.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            q.push(" AND strpos(lower(b.title), lower(")
                .push_bind(text.to_owned())
                .push(")) > 0");
        }
        // Keyset: the sort value, then the id, strictly after the last row of the previous page.
        let descending = !matches!(query.sort, BoardSort::Title);
        if let Some(after) = &after {
            q.push(" AND (");
            push_sort_key(&mut q, query.sort, me);
            q.push(", b.id) ")
                .push(if descending { "< (" } else { "> (" })
                .push_bind(after.v.clone())
                .push(match query.sort {
                    BoardSort::Title => "::text",
                    _ => "::timestamptz",
                })
                .push(", ")
                .push_bind(after.id)
                .push(")");
        }
        q.push(" ORDER BY ");
        push_sort_key(&mut q, query.sort, me);
        q.push(if descending {
            " DESC, b.id DESC"
        } else {
            " ASC, b.id ASC"
        });
        q.push(" LIMIT ").push_bind(i64::from(limit) + 1);
        let mut tx = self.begin(cx).await?;
        let rows = q.build().fetch_all(&mut *tx).await?;
        let mut boards: Vec<BoardRow> =
            rows.iter().map(repo::board_row).collect::<Result<_, _>>()?;
        let more = boards.len() > limit as usize;
        let last_key = match rows.get((limit as usize).saturating_sub(1)) {
            Some(row) if more => Some(row.try_get::<String, _>("sort_key")?),
            _ => None,
        };
        boards.truncate(limit as usize);
        let ids: Vec<Uuid> = boards.iter().map(|b| b.id).collect();
        let member_rows = repo::rows_for(&mut tx, &ids, &principal.principal_ids).await?;
        tx.rollback().await?;
        let items: Vec<BoardRecord> = boards
            .iter()
            .map(|row| {
                let rows: Vec<(Uuid, BoardRole)> = member_rows
                    .iter()
                    .filter(|(b, _, _)| *b == row.id)
                    .map(|(_, p, r)| (*p, *r))
                    .collect();
                let role = effective_role(
                    principal,
                    &Access {
                        owner: row.owner_id,
                        visibility: row.authz_visibility(),
                        org_role: row.org_role,
                        members: &rows,
                    },
                );
                to_board(row, role, me)
            })
            .collect();
        let next_cursor = match (last_key, items.last()) {
            (Some(v), Some(last)) => Some(encode_cursor(&Cursor {
                v,
                id: last.id.as_uuid(),
                q: bound,
            })),
            _ => None,
        };
        Ok(BoardPage { items, next_cursor })
    }

    #[tracing::instrument(skip_all, fields(board = %key))]
    pub(crate) async fn board_update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: BoardPatch,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<BoardRecord, Failure> {
        use crate::roles::Need;
        self.enabled(cx)?;
        let which = which_of(key)?;
        let title = patch.title.as_deref().map(check_title).transpose()?;
        if let Some(description) = patch.description.as_deref() {
            check_description(description)?;
        }
        if let Some(role) = patch.org_role {
            check_org_role(role)?;
        }
        let class = match &patch.data_class {
            Some(Some(name)) => Some(Some(check_class(name)?)),
            Some(None) => Some(None),
            None => None,
        };
        let sharing = patch.touches_sharing();
        let (action, need) = if sharing {
            (Action::Share, Need::Own)
        } else {
            (Action::Write, Need::Write)
        };
        // Folders are for members: a guest never files a board (as they never create one).
        if patch.folder_id.is_some() && cx.principal().role == Role::Guest {
            return Err(BoardsError::Forbidden.into());
        }
        let hint = self.archived_hint(cx, which, action).await;
        let mut tx = self.begin_write(cx).await?;
        // The folder is locked before the board, as the folder delete does, so the two never
        // wait on each other; a missing folder is a field error.
        let folder_project = match patch.folder_id {
            Some(Some(folder)) => Some(
                crate::folders::lock_shared(&mut tx, cx, folder)
                    .await?
                    .ok_or_else(|| {
                        invalid("/folder_id", "not_found", "There is no such folder.")
                    })?,
            ),
            _ => None,
        };
        let Loaded { row, role } = self
            .authorize_known(&mut tx, cx, which, action, need, true, hint)
            .await?;
        live_row(&row)?;
        // A board is filed in a folder of its own project only (ADR-0112).
        if let Some(folder_project) = folder_project
            && folder_project != crate::scope::effective(row.project_id)
        {
            return Err(invalid(
                "/folder_id",
                "project_mismatch",
                "The folder belongs to another project than the board.",
            )
            .into());
        }
        let me = me(cx);
        if let Some(expected) = expected.filter(|e| *e != row.version) {
            return Err(Failure::Stale {
                expected,
                current: Box::new(to_board(&row, Some(role), me)),
            });
        }
        if row.archived_at.is_some() {
            return Err(
                BoardsError::Conflict("The board is archived; unarchive it first.".into()).into(),
            );
        }
        if let Some(Some(class)) = class
            && !effective_classes(cx.principal()).contains(class)
        {
            return Err(BoardsError::Forbidden.into());
        }
        self.agent_write(cx, row.agent_policy)?;

        let mut after = row.clone();
        let mut reasons: Vec<&str> = Vec::new();
        let mut renamed = false;
        if let Some(t) = title.filter(|t| *t != row.title) {
            t.clone_into(&mut after.title);
            renamed = true;
        }
        if let Some(d) = patch
            .description
            .as_deref()
            .filter(|d| *d != row.description)
        {
            d.clone_into(&mut after.description);
        }
        if let Some(v) = patch.visibility.filter(|v| *v != row.visibility) {
            after.visibility = v;
            reasons.push("visibility");
        }
        if let Some(r) = patch.org_role.filter(|r| *r != row.org_role) {
            after.org_role = r;
            reasons.push("org_role");
        }
        let mut policy_changed = false;
        if let Some(p) = patch.agent_policy.filter(|p| *p != row.agent_policy) {
            after.agent_policy = p;
            policy_changed = true;
        }
        if let Some(c) = class {
            let new = c.map(|c| c.as_str().to_owned());
            if new != row.data_class {
                after.data_class = new;
                reasons.push("data_class");
            }
        }
        let mut moved_from = None;
        if let Some(f) = patch.folder_id.filter(|f| *f != row.folder_id) {
            after.folder_id = f;
            moved_from = Some(row.folder_id);
        }
        let unchanged = !renamed
            && moved_from.is_none()
            && !policy_changed
            && reasons.is_empty()
            && after.description == row.description;
        if unchanged {
            tx.rollback().await?;
            return Ok(to_board(&row, Some(role), me));
        }
        let saved = repo::save(&mut tx, &after, &stamp(cx)?).await?;
        if renamed {
            self.deps
                .graph
                .update_entity(
                    &mut tx,
                    saved.id,
                    EntityMetaPatch {
                        title: Some(saved.title.clone()),
                        chip_state: None,
                        acl: None,
                    },
                )
                .await?;
            let payload = BoardRenamedV1 {
                from: row.title.clone(),
                to: saved.title.clone(),
            };
            self.emit(&mut tx, BOARD_RENAMED, &saved, &payload, client_key)
                .await?;
        }
        if let Some(from_folder) = moved_from {
            let payload = BoardMovedV1 {
                from_folder,
                to_folder: saved.folder_id,
            };
            self.emit(&mut tx, BOARD_MOVED, &saved, &payload, client_key)
                .await?;
        }
        for reason in &reasons {
            self.publish_acl(&mut tx, &saved, reason, client_key)
                .await?;
        }
        if policy_changed {
            repo::notify_access(&mut tx, saved.id).await?;
        }
        tx.commit().await?;
        Ok(to_board(&saved, Some(role), me))
    }

    /// Sets the thumbnail (editors; agents never): no version bump, no event, no edit stamp.
    /// The replaced file is retired after the update commits.
    #[tracing::instrument(skip_all, fields(board = %key))]
    pub(crate) async fn thumbnail_set(
        &self,
        cx: &Ctx,
        key: &str,
        file_id: Uuid,
    ) -> Result<BoardRecord, Failure> {
        use crate::roles::Need;
        self.enabled(cx)?;
        let which = which_of(key)?;
        let hint = self.archived_hint(cx, which, Action::Write).await;
        let mut tx = self.begin_write(cx).await?;
        let Loaded { row, role } = self
            .authorize_known(&mut tx, cx, which, Action::Write, Need::Write, false, hint)
            .await?;
        live_row(&row)?;
        // The thumbnail is drawn in a person's browser; an agent has no way to and never sets one.
        if crate::service::is_agent(cx) {
            return Err(BoardsError::Forbidden.into());
        }
        if row.archived_at.is_some() {
            return Err(
                BoardsError::Conflict("The board is archived; unarchive it first.".into()).into(),
            );
        }
        if row.thumbnail_file_id == Some(file_id) {
            tx.rollback().await?;
            return Ok(to_board(&row, Some(role), me(cx)));
        }
        tx.rollback().await?;
        // Only a finished generated thumbnail of this board may be stored: a file id of another
        // entity would later be retired, and deleted, by the replacement. The files service
        // opens a connection of its own, so no transaction of this request is open while it is
        // asked; the board is locked and judged again in the transaction that stores the file.
        let own = self
            .deps
            .files_eraser
            .is_board_thumbnail(file_id, &row.key())
            .await
            .map_err(unavailable)?;
        if !own {
            return Err(BoardsError::Invalid(vec![FieldError::new(
                "/file_id",
                "invalid_thumbnail",
                "The file is not a thumbnail of this board.",
            )])
            .into());
        }
        let mut tx = self.begin_write(cx).await?;
        let Loaded { row, role } = self
            .authorize_known(&mut tx, cx, which, Action::Write, Need::Write, true, hint)
            .await?;
        live_row(&row)?;
        if row.archived_at.is_some() {
            return Err(
                BoardsError::Conflict("The board is archived; unarchive it first.".into()).into(),
            );
        }
        if row.thumbnail_file_id == Some(file_id) {
            tx.rollback().await?;
            return Ok(to_board(&row, Some(role), me(cx)));
        }
        sqlx::query("UPDATE boards.board SET thumbnail_file_id = $2 WHERE id = $1")
            .bind(row.id)
            .bind(file_id)
            .execute(&mut *tx)
            .await?;
        // The file coming back as the thumbnail is no longer an obligation; the replaced one is,
        // and the obligation commits with the replacement so a failure later loses nothing.
        sqlx::query("DELETE FROM boards.thumbnail_retirement WHERE board_id = $1 AND file_id = $2")
            .bind(row.id)
            .bind(file_id)
            .execute(&mut *tx)
            .await?;
        if let Some(previous) = row.thumbnail_file_id {
            sqlx::query(
                "INSERT INTO boards.thumbnail_retirement (board_id, file_id, created_at) \
                 VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
            )
            .bind(row.id)
            .bind(previous)
            .bind(cx.now())
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        if row.thumbnail_file_id.is_some()
            && let Err(error) = self.settle_retirements(Some(row.id)).await
        {
            // The obligation is stored: the housekeeping job retries it.
            tracing::warn!(?error, board = %row.id, "retiring a replaced thumbnail failed");
        }
        let mut after = row;
        after.thumbnail_file_id = Some(file_id);
        Ok(to_board(&after, Some(role), me(cx)))
    }

    /// The preview of a link for an embed card (plan BD7a, ADR-0057): a person with write access
    /// asks for it on purpose; an agent never does (agent-created embeds stay inert).
    pub(crate) async fn link_preview(
        &self,
        cx: &Ctx,
        key: &str,
        url: &str,
    ) -> Result<crate::unfurl::LinkPreview, Failure> {
        use crate::roles::Need;
        self.enabled(cx)?;
        let which = which_of(key)?;
        let hint = self.archived_hint(cx, which, Action::Write).await;
        let mut tx = self.begin(cx).await?;
        let loaded = self
            .authorize_known(&mut tx, cx, which, Action::Write, Need::Write, false, hint)
            .await?;
        live(&loaded)?;
        tx.rollback().await?;
        if crate::service::is_agent(cx) {
            return Err(BoardsError::Forbidden.into());
        }
        crate::unfurl::preview(
            url,
            &crate::unfurl::SystemResolver,
            &crate::unfurl::Policy::strict(),
        )
        .await
        .map_err(|e| BoardsError::Invalid(vec![FieldError::new("/url", "invalid", e.0)]).into())
    }

    pub(crate) async fn board_star(
        &self,
        cx: &Ctx,
        key: &str,
        starred: bool,
    ) -> Result<(), Failure> {
        use crate::roles::Need;
        self.enabled(cx)?;
        let which = which_of(key)?;
        let mut tx = self.begin_write(cx).await?;
        let loaded = self
            .authorize(&mut tx, cx, which, Action::Read, Need::Read, false)
            .await?;
        live(&loaded)?;
        let me = me(cx);
        sqlx::query(
            "UPDATE boards.board SET starred_by = CASE WHEN $2 THEN
                 array_append(array_remove(starred_by, $3), $3)
                 ELSE array_remove(starred_by, $3) END
             WHERE id = $1",
        )
        .bind(loaded.row.id)
        .bind(starred)
        .bind(me)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn board_opened(&self, cx: &Ctx, key: &str) -> Result<(), Failure> {
        use crate::roles::Need;
        self.enabled(cx)?;
        let which = which_of(key)?;
        let mut tx = self.begin_write(cx).await?;
        let loaded = self
            .authorize(&mut tx, cx, which, Action::Read, Need::Read, false)
            .await?;
        live(&loaded)?;
        sqlx::query(
            "UPDATE boards.board SET last_opened = jsonb_set(last_opened, ARRAY[$2::text],
                 to_jsonb($3::text), true)
             WHERE id = $1",
        )
        .bind(loaded.row.id)
        .bind(me(cx).to_string())
        .bind(cx.now().to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    #[tracing::instrument(skip_all, fields(board = %key))]
    pub(crate) async fn board_duplicate(
        &self,
        cx: &Ctx,
        key: &str,
        input: DuplicateBoard,
        client_key: Option<&str>,
    ) -> Result<BoardRecord, Failure> {
        use crate::roles::Need;
        self.enabled(cx)?;
        require_module(cx.principal(), Action::Write).map_err(|e| match e {
            BoardsError::NotFound => BoardsError::Forbidden,
            other => other,
        })?;
        self.agent_grant_write(cx)?;
        let which = which_of(key)?;
        let wanted = input.title.as_deref().map(check_title).transpose()?;
        let mut tx = self.begin_write(cx).await?;
        let loaded = self
            .authorize(&mut tx, cx, which, Action::Read, Need::Read, false)
            .await?;
        live(&loaded)?;
        let source = loaded.row;
        let me = me(cx);
        let copy_title = match wanted {
            Some(t) => t.to_owned(),
            None => format!("Copy of {}", source.title)
                .chars()
                .take(MAX_TITLE)
                .collect(),
        };
        // A restricted source keeps its people: the copy is restricted to the same set, with the
        // old owner and co-owners as editors; the caller owns it.
        let members: Vec<(Uuid, BoardRole)> = if source.visibility == BoardVisibility::Restricted {
            repo::members(&mut tx, source.id)
                .await?
                .into_iter()
                .filter(|m| m.principal != me)
                .map(|m| (m.principal, m.role.min(BoardRole::Editor)))
                .collect()
        } else {
            Vec::new()
        };
        tx.rollback().await?;
        // Read the document first: a store that is down fails before anything is created. The
        // document is read through the collaboration leader, which uses a connection of its
        // own, so no transaction of this request is open while it is read.
        let items = self.deps.docs.load_items(source.id).await?;
        let mut tx = self.begin_write(cx).await?;
        let row = self
            .insert_new(
                &mut tx,
                cx,
                &Spec {
                    title: &copy_title,
                    description: &source.description,
                    visibility: source.visibility,
                    org_role: source.org_role,
                    agent_policy: source.agent_policy,
                    data_class: source.data_class.as_deref(),
                    source: Some(json!({"kind": "copy", "ref": source.key()})),
                    item_count: i32::try_from(items.len()).unwrap_or(i32::MAX),
                    members,
                    template: None,
                    // A copy stays in its source's project.
                    project_id: crate::scope::effective(source.project_id),
                },
                client_key,
            )
            .await?;
        tx.commit().await?;
        if !items.is_empty() {
            let ops = items
                .into_iter()
                .map(|i| ItemOp::Add(Box::new(i)))
                .collect();
            if let Err(error) = self.deps.docs.apply_ops_as_caller(row.id, ops, cx).await {
                // The copy has no content: take it back rather than leave an empty board.
                tracing::error!(%error, "copying a board's document failed; removing the copy");
                if let Err(purge) = self.purge_ids(&[row.id], &[], true).await {
                    tracing::error!(error = ?purge, "removing the failed copy failed");
                }
                return Err(error.into());
            }
            self.project_after(row.id).await;
        }
        Ok(to_board(&row, Some(BoardRole::Owner), me))
    }

    #[tracing::instrument(skip_all, fields(board = %key))]
    pub(crate) async fn board_archive(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<BoardRecord, Failure> {
        self.enabled(cx)?;
        let which = which_of(key)?;
        let hint = self.archived_hint(cx, which, Action::Delete).await;
        let mut tx = self.begin_write(cx).await?;
        let Loaded { row, role } = self.owned(&mut tx, cx, which, hint).await?;
        live_row(&row)?;
        stale(&row, role, expected, me(cx))?;
        if row.archived_at.is_some() {
            return Ok(to_board(&row, Some(role), me(cx)));
        }
        let mut after = row;
        after.archived_at = Some(cx.now());
        let saved = repo::save(&mut tx, &after, &stamp(cx)?).await?;
        self.deps.graph.archive(&mut tx, saved.id).await?;
        self.emit(
            &mut tx,
            BOARD_ARCHIVED,
            &saved,
            &BoardArchivedV1 {},
            client_key,
        )
        .await?;
        self.publish_acl(&mut tx, &saved, "archived", client_key)
            .await?;
        tx.commit().await?;
        Ok(to_board(&saved, Some(role), me(cx)))
    }

    #[tracing::instrument(skip_all, fields(board = %key))]
    pub(crate) async fn board_unarchive(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<BoardRecord, Failure> {
        self.enabled(cx)?;
        let which = which_of(key)?;
        let hint = self.archived_hint(cx, which, Action::Delete).await;
        let mut tx = self.begin_write(cx).await?;
        let Loaded { row, role } = self.owned(&mut tx, cx, which, hint).await?;
        live_row(&row)?;
        stale(&row, role, expected, me(cx))?;
        if row.archived_at.is_none() {
            return Ok(to_board(&row, Some(role), me(cx)));
        }
        let mut after = row;
        after.archived_at = None;
        let saved = repo::save(&mut tx, &after, &stamp(cx)?).await?;
        self.deps.graph.restore(&mut tx, saved.id).await?;
        let payload = BoardRestoredV1 {
            from: "archived".to_owned(),
        };
        self.emit(&mut tx, BOARD_RESTORED, &saved, &payload, client_key)
            .await?;
        self.publish_acl(&mut tx, &saved, "unarchived", client_key)
            .await?;
        tx.commit().await?;
        Ok(to_board(&saved, Some(role), me(cx)))
    }

    #[tracing::instrument(skip_all, fields(board = %key))]
    pub(crate) async fn board_delete(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<(), Failure> {
        self.enabled(cx)?;
        let which = which_of(key)?;
        let hint = self.archived_hint(cx, which, Action::Delete).await;
        let mut tx = self.begin_write(cx).await?;
        self.delete_in(&mut tx, cx, which, hint, expected, client_key)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Trashes the board inside `tx` (the caller commits): the row is locked, the version
    /// checked against `expected`, the graph and the events follow.
    pub(crate) async fn delete_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        hint: Option<crate::service::ArchivedHint>,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<(), Failure> {
        let Loaded { row, role } = self.owned(tx, cx, which, hint).await?;
        if row.deleted_at.is_some() {
            // Already in the trash: deleting again changes nothing.
            return Ok(());
        }
        stale(&row, role, expected, me(cx))?;
        let mut after = row;
        after.deleted_at = Some(cx.now());
        after.deleted_by = Some(me(cx));
        let saved = repo::save(tx, &after, &stamp(cx)?).await?;
        self.deps.graph.delete(tx, saved.id).await?;
        self.emit(tx, BOARD_DELETED, &saved, &BoardDeletedV1 {}, client_key)
            .await?;
        self.publish_acl(tx, &saved, "deleted", client_key).await?;
        Ok(())
    }

    #[tracing::instrument(skip_all, fields(board = %key))]
    pub(crate) async fn board_restore(
        &self,
        cx: &Ctx,
        key: &str,
        client_key: Option<&str>,
    ) -> Result<BoardRecord, Failure> {
        self.enabled(cx)?;
        let which = which_of(key)?;
        let hint = self.archived_hint(cx, which, Action::Delete).await;
        let mut tx = self.begin_write(cx).await?;
        let Loaded { row, role } = self.owned(&mut tx, cx, which, hint).await?;
        let Some(deleted_at) = row.deleted_at else {
            return Ok(to_board(&row, Some(role), me(cx)));
        };
        // A purge that claimed the board may already have erased its files.
        let claimed: bool =
            sqlx::query_scalar("SELECT purge_claim IS NOT NULL FROM boards.board WHERE id = $1")
                .bind(row.id)
                .fetch_one(&mut *tx)
                .await?;
        if claimed {
            return Err(
                BoardsError::Conflict("The board is being deleted for good.".into()).into(),
            );
        }
        let in_trash = cx.now().as_jiff().duration_since(deleted_at.as_jiff());
        if in_trash > jiff::SignedDuration::from_hours(24 * TRASH_DAYS) {
            return Err(BoardsError::Conflict(
                "The board has been in the trash for more than 30 days.".into(),
            )
            .into());
        }
        let mut after = row;
        after.deleted_at = None;
        after.deleted_by = None;
        after.archived_at = None;
        let saved = repo::save(&mut tx, &after, &stamp(cx)?).await?;
        self.deps.graph.restore(&mut tx, saved.id).await?;
        let payload = BoardRestoredV1 {
            from: "deleted".to_owned(),
        };
        self.emit(&mut tx, BOARD_RESTORED, &saved, &payload, client_key)
            .await?;
        self.publish_acl(&mut tx, &saved, "restored", client_key)
            .await?;
        tx.commit().await?;
        Ok(to_board(&saved, Some(role), me(cx)))
    }

    /// Locks a board for archive, delete and restore: the Delete ceiling (agents never) and the
    /// owner role.
    async fn owned(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        hint: Option<crate::service::ArchivedHint>,
    ) -> Result<Loaded, Failure> {
        self.authorize_known(
            tx,
            cx,
            which,
            Action::Delete,
            crate::roles::Need::Own,
            true,
            hint,
        )
        .await
    }
}

/// A trashed board does not exist for reads and edits.
fn live(loaded: &Loaded) -> Result<(), BoardsError> {
    live_row(&loaded.row)
}

fn live_row(row: &BoardRow) -> Result<(), BoardsError> {
    if row.deleted_at.is_some() {
        Err(BoardsError::NotFound)
    } else {
        Ok(())
    }
}

fn stale(
    row: &BoardRow,
    role: BoardRole,
    expected: Option<Version>,
    me: Uuid,
) -> Result<(), Failure> {
    match expected.filter(|e| *e != row.version) {
        Some(expected) => Err(Failure::Stale {
            expected,
            current: Box::new(to_board(row, Some(role), me)),
        }),
        None => Ok(()),
    }
}
