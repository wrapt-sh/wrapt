//! What the widgets handlers call: authorization-aware reads and writes on the fixture's
//! storage functions and the link graph (ADR-0004 D16). Every function takes the caller's
//! [`Ctx`] and works in one transaction as the `fx_widgets` role.
//!
//! A widget the caller cannot read is `404 not_found` with no detail, identical to an unknown or
//! malformed key; the visibility predicate is the link graph's, the same one the collection
//! compiler applies.

use std::collections::HashMap;

use sqlx::postgres::PgRow;
use sqlx::{Postgres, QueryBuilder, Row};
use uuid::Uuid;
use wrapt_authz::{
    Action, AuthzError, ModuleTerm, Resource, Visibility, Visible, require, visibility_predicate,
};
use wrapt_core::principal::{DataClass, Principal};
use wrapt_core::refs::{Prefix, Ref};
use wrapt_core::{Ctx, ErrorCode, FieldError, Problem, Version, VersionConflict};
use wrapt_db::fragment;
use wrapt_db::{DbError, Tx};
use wrapt_graph::{Acl, EntityMetaPatch, NewEntity, ResolveState};
use wrapt_http::query::{self, QueryResult, RunInputs};
use wrapt_http::{ApiError, path::KeyOrId};

use super::WidgetsHttp;
use super::dto::{Widget, WidgetCreate, WidgetPatch};
use super::fields::fields;
use crate::{
    NewWidget, SCHEMA, WidgetId, WidgetPatch as StoredPatch, WidgetRow, archive as store_archive,
    get_by_id, insert_with_id, update as store_update,
};

const WG: Prefix = Prefix::new("WG");
const GD: &str = "GD";

/// The columns a list query selects, with the registry's alias.
const SELECT: &str = "w.id, w.number, w.version, w.title, w.note, w.status, w.priority, \
    w.labels, w.assignee, w.gadget_id, w.due_on, w.created_at, w.updated_at, w.archived_at";

/// A widget with the version and id its response declares.
pub(super) struct Done {
    pub(super) widget: Widget,
    pub(super) id: Uuid,
    /// The gadget whose key the widget shows, only when the principal could see it: the response
    /// declares it, so a replay is authorized for it again.
    pub(super) gadget: Option<Uuid>,
    /// Whether the row references a gadget, shown or not: the representation then depends on
    /// the principal's access to that gadget, so it must never be answered with a `304`.
    pub(super) references_gadget: bool,
}

impl Done {
    /// Every entity the response carries content of: the widget, then its gadget.
    pub(super) fn resource_ids(&self) -> impl Iterator<Item = Uuid> {
        std::iter::once(self.id).chain(self.gadget)
    }
}

fn not_found() -> ApiError {
    ApiError::from_code(ErrorCode::NotFound)
}

fn db(e: sqlx::Error) -> ApiError {
    ApiError::from(DbError::from(e))
}

fn invalid_gadget() -> ApiError {
    ApiError::new(
        Problem::new(ErrorCode::ValidationFailed)
            .detail("1 field(s) are invalid.")
            .errors(vec![FieldError::new(
                "/gadget",
                "invalid",
                "not the key of a gadget you can read",
            )]),
    )
}

/// Pushes `wrapt_authz`'s visibility predicate for `principal` over `alias`.
fn push_visible(
    qb: &mut QueryBuilder<Postgres>,
    principal: &Principal,
    alias: &str,
    level: Visible,
    module: ModuleTerm<'_>,
) -> Result<(), ApiError> {
    let predicate = visibility_predicate(principal, alias, level, module)
        .map_err(|_| ApiError::from_code(ErrorCode::Internal))?;
    fragment::push(qb, &predicate);
    Ok(())
}

/// The ids among `ids` that are live (not deleted) widgets `principal` can read, in one query with
/// the visibility predicate the collection compiler uses.
pub(super) async fn readable(
    tx: &mut Tx,
    principal: &Principal,
    ids: &[Uuid],
) -> Result<Vec<Uuid>, ApiError> {
    let mut qb = QueryBuilder::<Postgres>::new(
        "SELECT w.id FROM fx_widgets.widget w WHERE w.deleted_at IS NULL AND w.id = ANY(",
    );
    qb.push_bind(ids.to_vec());
    qb.push(") AND ");
    push_visible(
        &mut qb,
        principal,
        "w",
        Visible::Content,
        ModuleTerm::Fixed("widgets"),
    )?;
    qb.build_query_scalar::<Uuid>()
        .fetch_all(&mut **tx)
        .await
        .map_err(db)
}

/// Every column of [`WidgetRow`], with the table alias `w`.
const ROW_COLUMNS: &str = "w.id, w.version, w.title, w.note, w.due_on, w.created_at, \
    w.updated_at, w.number, w.status, w.priority, w.labels, w.assignee, w.gadget_id, \
    w.archived_at, w.deleted_at, w.visibility, w.acl_principals, w.data_class";

/// Reads a [`WidgetRow`] selected with [`ROW_COLUMNS`].
fn widget_row(row: &PgRow) -> Result<WidgetRow, sqlx::Error> {
    Ok(WidgetRow {
        id: row.try_get("id")?,
        version: row.try_get("version")?,
        title: row.try_get("title")?,
        note: row.try_get("note")?,
        due_on: row.try_get("due_on")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        number: row.try_get("number")?,
        status: row.try_get("status")?,
        priority: row.try_get("priority")?,
        labels: row.try_get("labels")?,
        assignee: row.try_get("assignee")?,
        gadget_id: row.try_get("gadget_id")?,
        archived_at: row.try_get("archived_at")?,
        deleted_at: row.try_get("deleted_at")?,
        visibility: row.try_get("visibility")?,
        acl_principals: row.try_get("acl_principals")?,
        data_class: row.try_get("data_class")?,
    })
}

/// The one statement that reads a live widget's content: the whole row together with the Content
/// visibility predicate, by key or by id. Reading the row in one statement and checking it in
/// another would let a concurrent change (a restricted row sanitized and opened, say) pair the
/// content of one version with the authorization of the next. `None` for a key of another
/// resource or out of range, which is a `404` before any query.
fn read_query(
    principal: &Principal,
    key: KeyOrId,
) -> Result<Option<QueryBuilder<Postgres>>, ApiError> {
    let mut qb = QueryBuilder::<Postgres>::new(format!(
        "SELECT {ROW_COLUMNS} FROM fx_widgets.widget w WHERE w.deleted_at IS NULL AND "
    ));
    match key {
        KeyOrId::Key(k) => {
            if k.prefix().as_str() != WG.as_str() {
                return Ok(None);
            }
            let Ok(number) = i64::try_from(k.number()) else {
                return Ok(None);
            };
            qb.push("w.number = ").push_bind(number);
        }
        KeyOrId::Id(id) => {
            qb.push("w.id = ").push_bind(id);
        }
    }
    qb.push(" AND ");
    push_visible(
        &mut qb,
        principal,
        "w",
        Visible::Content,
        ModuleTerm::Fixed("widgets"),
    )?;
    Ok(Some(qb))
}

/// The live widget `key` names, when `principal` can read it: one statement selects the content
/// and applies the visibility predicate, so what is returned is the version that was authorized.
async fn load(tx: &mut Tx, principal: &Principal, key: KeyOrId) -> Result<WidgetRow, ApiError> {
    let Some(mut qb) = read_query(principal, key)? else {
        return Err(not_found());
    };
    let row = qb
        .build()
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?
        .ok_or_else(not_found)?;
    widget_row(&row).map_err(db)
}

/// Locks the live widget `key` names when `principal` can read it, and returns its id. One
/// statement: under READ COMMITTED Postgres waits for a concurrent writer and then re-evaluates
/// the `WHERE` on the newest row version, so a widget restricted or deleted in the meantime
/// yields no row (`404`). The lock holds until the transaction ends, so the row read and
/// authorized afterwards is the row that is written and shown.
async fn lock(tx: &mut Tx, principal: &Principal, key: KeyOrId) -> Result<WidgetId, ApiError> {
    let mut qb = QueryBuilder::<Postgres>::new(
        "SELECT w.id FROM fx_widgets.widget w WHERE w.deleted_at IS NULL AND ",
    );
    match key {
        KeyOrId::Key(k) => {
            if k.prefix().as_str() != WG.as_str() {
                return Err(not_found());
            }
            let number = i64::try_from(k.number()).map_err(|_| not_found())?;
            qb.push("w.number = ").push_bind(number);
        }
        KeyOrId::Id(id) => {
            qb.push("w.id = ").push_bind(id);
        }
    }
    qb.push(" AND ");
    push_visible(
        &mut qb,
        principal,
        "w",
        Visible::Content,
        ModuleTerm::Fixed("widgets"),
    )?;
    qb.push(" FOR UPDATE OF w");
    let id = qb
        .build_query_scalar::<Uuid>()
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?
        .ok_or_else(not_found)?;
    Ok(WidgetId::from_uuid(id))
}

/// Locks the widget `key` names, then reads it and requires write access under its own policy.
async fn load_for_write(
    tx: &mut Tx,
    principal: &Principal,
    key: KeyOrId,
) -> Result<WidgetRow, ApiError> {
    let id = lock(tx, principal, key).await?;
    let row = match get_by_id(tx, id).await {
        Ok(row) => row,
        Err(DbError::NotFound) => return Err(not_found()),
        Err(other) => return Err(other.into()),
    };
    if row.deleted_at.is_some() {
        return Err(not_found());
    }
    require_write_row(principal, &row)?;
    Ok(row)
}

/// The keys (`GD-3`) of the gadgets among `ids` that `principal` knows exist.
async fn gadget_keys(
    tx: &mut Tx,
    principal: &Principal,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, String>, ApiError> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut qb = QueryBuilder::<Postgres>::new(
        "SELECT e.id, e.prefix, e.number FROM graph.entity e \
         WHERE e.prefix IS NOT NULL AND e.number IS NOT NULL AND e.id = ANY(",
    );
    qb.push_bind(ids.to_vec());
    qb.push(") AND ");
    push_visible(
        &mut qb,
        principal,
        "e",
        Visible::Existence,
        ModuleTerm::Column("module"),
    )?;
    let rows = qb.build().fetch_all(&mut **tx).await.map_err(db)?;
    rows.iter()
        .map(|row| {
            let id: Uuid = row.try_get("id")?;
            let prefix: String = row.try_get("prefix")?;
            let number: i64 = row.try_get("number")?;
            Ok((id, format!("{prefix}-{number}")))
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(db)
}

/// The ids among `ids` of gadgets `principal` knows exist: what a replay of a response that showed
/// a gadget key re-checks.
pub(super) async fn visible_gadgets(
    tx: &mut Tx,
    principal: &Principal,
    ids: &[Uuid],
) -> Result<Vec<Uuid>, ApiError> {
    // Only gadgets count: a widget that is no longer readable is still a graph entity.
    let gd = format!("{GD}-");
    Ok(gadget_keys(tx, principal, ids)
        .await?
        .into_iter()
        .filter(|(_, key)| key.starts_with(&gd))
        .map(|(id, _)| id)
        .collect())
}

/// The id of the gadget `key` names, when `principal` can read it.
async fn resolve_gadget(
    st: &WidgetsHttp,
    tx: &mut Tx,
    principal: &Principal,
    key: &str,
) -> Result<Uuid, ApiError> {
    let reference: Ref = key.parse().map_err(|_| invalid_gadget())?;
    match &reference {
        Ref::Key(k) if k.child.is_none() && k.key.prefix().as_str() == GD => {}
        _ => return Err(invalid_gadget()),
    }
    let resolution = st.graph.resolve_one(tx, principal, &reference).await?;
    match (resolution.state, resolution.id) {
        (ResolveState::Active | ResolveState::Archived, Some(id)) => Ok(id),
        _ => Err(invalid_gadget()),
    }
}

fn key_of(id: Uuid, number: Option<i64>) -> String {
    number.map_or_else(|| id.to_string(), |n| format!("WG-{n}"))
}

fn widget_of(row: &WidgetRow, gadget: Option<String>) -> Widget {
    Widget {
        id: row.id.as_uuid(),
        key: key_of(row.id.as_uuid(), row.number),
        version: row.version,
        title: row.title.clone(),
        note: row.note.clone(),
        status: row.status.clone(),
        priority: row.priority,
        labels: row.labels.clone(),
        assignee: row.assignee,
        gadget,
        due_on: row.due_on,
        created_at: row.created_at,
        updated_at: row.updated_at,
        archived_at: row.archived_at,
    }
}

/// The widget response for `row`, with its gadget's key when the principal can see it.
async fn present(tx: &mut Tx, principal: &Principal, row: &WidgetRow) -> Result<Done, ApiError> {
    let shown = match row.gadget_id {
        Some(g) => gadget_keys(tx, principal, &[g])
            .await?
            .remove(&g)
            .map(|key| (g, key)),
        None => None,
    };
    Ok(Done {
        gadget: shown.as_ref().map(|(id, _)| *id),
        references_gadget: row.gadget_id.is_some(),
        widget: widget_of(row, shown.map(|(_, key)| key)),
        id: row.id.as_uuid(),
    })
}

/// `412 version_conflict` for `conflict`, with the widget as it is now so the client can merge.
/// The row is locked by the caller, and is read again and checked as readable; a widget the
/// caller cannot read is `404`, never a conflict that carries its content.
async fn stale(
    tx: &mut Tx,
    principal: &Principal,
    id: WidgetId,
    conflict: impl Into<ApiError>,
) -> ApiError {
    let error: ApiError = conflict.into();
    let current = async {
        let row = get_by_id(tx, id).await?;
        // A second guard behind the row lock: never show content the caller cannot read.
        if readable(tx, principal, &[row.id.as_uuid()])
            .await?
            .is_empty()
        {
            return Ok(None);
        }
        present(tx, principal, &row).await.map(Some)
    }
    .await;
    match current {
        Ok(None) => not_found(),
        Ok(Some(done)) => match serde_json::to_value(&done.widget) {
            Ok(json) => done
                .gadget
                .into_iter()
                .fold(error.with_current(done.id, json), ApiError::with_resource),
            Err(_) => error,
        },
        Err(_) => error,
    }
}

/// The module a widget belongs to, for authorization.
const MODULE: &str = "widgets";

/// The policy a new widget is created with: the link graph's ACL and the authorization check
/// for the create both read it, so they cannot drift.
fn new_widget_acl() -> Acl {
    Acl::org()
}

/// Requires `Action::Write` on a row with the given policy.
fn require_write(
    principal: &Principal,
    id: Uuid,
    visibility: Visibility,
    acl_principals: &[Uuid],
    data_class: Option<DataClass>,
) -> Result<(), AuthzError> {
    require(
        principal,
        Action::Write,
        &Resource {
            id,
            module: MODULE,
            visibility,
            acl_principals,
            data_class,
        },
    )
}

/// A create targets a collection that exists: a caller who cannot read the module is `403`, not
/// `404`.
fn require_create(principal: &Principal) -> Result<(), ApiError> {
    let acl = new_widget_acl();
    require_write(
        principal,
        Uuid::nil(),
        acl.visibility,
        &acl.principals,
        acl.data_class,
    )
    .map_err(|e| match e {
        AuthzError::NotFound => ApiError::from_code(ErrorCode::Forbidden),
        other => ApiError::from(other),
    })
}

/// Requires write access to the widget `row`, with its own policy; one the caller cannot read
/// is `404`.
fn require_write_row(principal: &Principal, row: &WidgetRow) -> Result<(), ApiError> {
    let visibility = Visibility::parse(&row.visibility)
        .ok_or_else(|| ApiError::from_code(ErrorCode::Internal))?;
    let data_class = row
        .data_class
        .as_deref()
        .map(str::parse::<DataClass>)
        .transpose()
        .map_err(|_| ApiError::from_code(ErrorCode::Internal))?;
    require_write(
        principal,
        row.id.as_uuid(),
        visibility,
        &row.acl_principals,
        data_class,
    )
    .map_err(ApiError::from)
}

/// Creates a widget: registers `WG-n` in the link graph and inserts the row in one transaction.
pub(super) async fn create(
    st: &WidgetsHttp,
    ctx: &Ctx,
    body: WidgetCreate,
) -> Result<Done, ApiError> {
    let principal = ctx.principal();
    require_create(principal)?;
    let mut tx = Tx::begin(&st.db, SCHEMA, ctx).await?;
    let gadget_id = match &body.gadget {
        Some(key) => Some(resolve_gadget(st, &mut tx, principal, key).await?),
        None => None,
    };
    let id = WidgetId::new();
    let key = st
        .graph
        .register_entity(
            &mut tx,
            NewEntity {
                id: id.as_uuid(),
                prefix: WG,
                title: body.title.clone(),
                chip_state: None,
                acl: new_widget_acl(),
            },
        )
        .await?;
    let mut new = NewWidget::new(body.title, ctx.now());
    new.note = body.note;
    new.due_on = body.due_on;
    new.number = Some(i64::try_from(key.number()).map_err(|_| not_found())?);
    if let Some(status) = body.status {
        new.status = status;
    }
    new.priority = body.priority;
    new.labels = body.labels;
    new.assignee = body.assignee;
    new.gadget_id = gadget_id;
    insert_with_id(&mut tx, id, new).await?;
    let row = get_by_id(&mut tx, id).await?;
    let done = present(&mut tx, principal, &row).await?;
    tx.commit().await?;
    Ok(done)
}

/// Reads one widget by key or id.
pub(super) async fn get(st: &WidgetsHttp, ctx: &Ctx, key: KeyOrId) -> Result<Done, ApiError> {
    let principal = ctx.principal();
    let mut tx = Tx::begin(&st.db, SCHEMA, ctx).await?;
    let row = load(&mut tx, principal, key).await?;
    present(&mut tx, principal, &row).await
}

/// Applies a merge patch when `expected` is `None` or the current version.
pub(super) async fn update(
    st: &WidgetsHttp,
    ctx: &Ctx,
    key: KeyOrId,
    expected: Option<Version>,
    patch: WidgetPatch,
) -> Result<Done, ApiError> {
    let principal = ctx.principal();
    let mut tx = Tx::begin(&st.db, SCHEMA, ctx).await?;
    let row = load_for_write(&mut tx, principal, key).await?;
    let id = row.id;
    let gadget_id = match &patch.gadget {
        Some(Some(key)) => Some(Some(resolve_gadget(st, &mut tx, principal, key).await?)),
        Some(None) => Some(None),
        None => None,
    };
    let title = patch.title.clone();
    let stored = StoredPatch {
        title: patch.title,
        note: patch.note,
        due_on: patch.due_on,
        status: patch.status,
        priority: patch.priority,
        labels: patch.labels,
        assignee: patch.assignee,
        gadget_id,
        ..StoredPatch::default()
    };
    match store_update(&mut tx, id, expected, stored).await {
        Ok(_) => {}
        Err(DbError::VersionConflict(conflict)) => {
            return Err(stale(&mut tx, principal, id, conflict).await);
        }
        Err(other) => return Err(other.into()),
    }
    if let Some(title) = title {
        st.graph
            .update_entity(
                &mut tx,
                id.as_uuid(),
                EntityMetaPatch {
                    title: Some(title),
                    ..EntityMetaPatch::default()
                },
            )
            .await?;
    }
    let row = get_by_id(&mut tx, id).await?;
    let done = present(&mut tx, principal, &row).await?;
    tx.commit().await?;
    Ok(done)
}

/// Archives a widget; archiving an archived widget changes nothing.
pub(super) async fn archive(
    st: &WidgetsHttp,
    ctx: &Ctx,
    key: KeyOrId,
    expected: Option<Version>,
) -> Result<Done, ApiError> {
    let principal = ctx.principal();
    let mut tx = Tx::begin(&st.db, SCHEMA, ctx).await?;
    let row = load_for_write(&mut tx, principal, key).await?;
    let id = row.id;
    if row.archived_at.is_some() {
        if let Some(expected) = expected.filter(|e| *e != row.version) {
            let conflict = VersionConflict {
                expected,
                actual: row.version,
            };
            return Err(stale(&mut tx, principal, id, conflict).await);
        }
        return present(&mut tx, principal, &row).await;
    }
    match store_archive(&mut tx, id, expected).await {
        Ok(_) => {}
        Err(DbError::VersionConflict(conflict)) => {
            return Err(stale(&mut tx, principal, id, conflict).await);
        }
        Err(other) => return Err(other.into()),
    }
    st.graph.archive(&mut tx, id.as_uuid()).await?;
    let row = get_by_id(&mut tx, id).await?;
    let done = present(&mut tx, principal, &row).await?;
    tx.commit().await?;
    Ok(done)
}

/// A listed widget before its gadget key is looked up.
struct Listed {
    widget: Widget,
    gadget_id: Option<Uuid>,
}

fn read_row(row: &PgRow) -> Result<Listed, sqlx::Error> {
    let id: Uuid = row.try_get("id")?;
    let number: Option<i64> = row.try_get("number")?;
    let gadget_id: Option<Uuid> = row.try_get("gadget_id")?;
    Ok(Listed {
        widget: Widget {
            id,
            key: key_of(id, number),
            version: row.try_get("version")?,
            title: row.try_get("title")?,
            note: row.try_get("note")?,
            status: row.try_get("status")?,
            priority: row.try_get("priority")?,
            labels: row.try_get("labels")?,
            assignee: row.try_get("assignee")?,
            gadget: None,
            due_on: row.try_get("due_on")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
            archived_at: row.try_get("archived_at")?,
        },
        gadget_id,
    })
}

fn listed(result: &QueryResult<Listed>) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = match result {
        QueryResult::Page(page) => page.items.iter().filter_map(|l| l.gadget_id).collect(),
        QueryResult::Grouped(grouped) => grouped
            .groups
            .iter()
            .flat_map(|g| g.items.iter().filter_map(|l| l.gadget_id))
            .collect(),
    };
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn finish(result: QueryResult<Listed>, keys: &HashMap<Uuid, String>) -> QueryResult<Widget> {
    let widget = |l: Listed| Widget {
        gadget: l.gadget_id.and_then(|g| keys.get(&g).cloned()),
        ..l.widget
    };
    match result {
        QueryResult::Page(page) => QueryResult::Page(page.map(widget)),
        QueryResult::Grouped(grouped) => QueryResult::Grouped(wrapt_core::page::GroupedPage {
            groups: grouped
                .groups
                .into_iter()
                .map(|g| wrapt_core::page::Group {
                    key: g.key,
                    count: g.count,
                    items: g.items.into_iter().map(widget).collect(),
                    next_cursor: g.next_cursor,
                })
                .collect(),
        }),
    }
}

/// Runs a collection query for the caller: the visibility predicate, the lifecycle predicate and
/// the filter apply together.
pub(super) async fn query(
    st: &WidgetsHttp,
    ctx: &Ctx,
    request: wrapt_core::query::QueryRequest,
) -> Result<QueryResult<Widget>, ApiError> {
    let user = ctx.actor().user_id();
    let principal = ctx.principal();
    let mut tx = Tx::begin(&st.db, SCHEMA, ctx).await?;
    let inputs = RunInputs {
        principal,
        me: user,
        now: ctx.now(),
    };
    let result = query::run(
        &mut tx,
        &st.graph,
        fields(),
        &request,
        &inputs,
        SELECT,
        read_row,
    )
    .await?;
    let keys = gadget_keys(&mut tx, principal, &listed(&result)).await?;
    Ok(finish(result, &keys))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrapt_core::id::UserId;
    use wrapt_core::principal::{PrincipalKind, Role};

    fn member() -> Principal {
        Principal::new(UserId::new(), Role::Member, PrincipalKind::Pat)
    }

    /// The Content predicate's text as it appears after one earlier bind (the key or the id):
    /// its placeholders start at `$2`.
    fn predicate_after_one_bind(principal: &Principal) -> String {
        let text = visibility_predicate(
            principal,
            "w",
            Visible::Content,
            ModuleTerm::Fixed("widgets"),
        )
        .unwrap()
        .sql_with_placeholders();
        let mut out = String::new();
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            out.push(c);
            if c == '$' {
                let mut digits = String::new();
                while let Some(d) = chars.next_if(char::is_ascii_digit) {
                    digits.push(d);
                }
                out.push_str(&(digits.parse::<u32>().unwrap() + 1).to_string());
            }
        }
        out
    }

    /// The text of the function `name`, up to the next top-level closing brace.
    fn body_of<'a>(source: &'a str, name: &str) -> &'a str {
        let start = source
            .find(name)
            .unwrap_or_else(|| panic!("no `{name}` in the service"));
        let rest = &source[start..];
        &rest[..rest.find("\n}\n").expect("the function ends")]
    }

    #[test]
    fn a_read_selects_the_row_and_its_visibility_in_one_statement() {
        let principal = member();
        let key: KeyOrId = "WG-1".parse().unwrap();
        let qb = read_query(&principal, key).unwrap().unwrap();
        let sql = qb.sql().as_str().to_owned();
        assert!(sql.starts_with(&format!("SELECT {ROW_COLUMNS} FROM fx_widgets.widget w")));
        // the predicate's text, with the binds renumbered after the key's
        let predicate = predicate_after_one_bind(&principal);
        assert!(
            predicate.contains('$'),
            "a member's predicate binds: {predicate}"
        );
        assert!(
            sql.contains(&predicate),
            "the statement lacks the visibility predicate: {sql}"
        );
        assert!(sql.contains("w.deleted_at IS NULL"));
        let by_id: KeyOrId = Uuid::nil().to_string().parse().unwrap();
        let sql = read_query(&principal, by_id)
            .unwrap()
            .unwrap()
            .sql()
            .as_str()
            .to_owned();
        assert!(sql.contains("w.id = $1 AND "), "{sql}");
        assert!(sql.contains(&predicate), "{sql}");
    }

    #[test]
    fn get_reads_a_widget_only_through_the_one_statement() {
        let source = include_str!("service.rs");
        let production = &source[..source.find("#[cfg(test)]").unwrap()];
        // `get` and `load` never call the storage functions that read without the predicate
        for name in ["pub(super) async fn get(", "async fn load("] {
            let body = body_of(production, name);
            assert!(
                !body.contains("get_by_id") && !body.contains("get_by_number"),
                "{name} reads a row without the visibility predicate"
            );
        }
        assert!(body_of(production, "pub(super) async fn get(").contains("load("));
        assert!(body_of(production, "async fn load(").contains("read_query("));
    }
}
