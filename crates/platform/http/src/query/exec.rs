//! Running a query: [`run`] validates, resolves refs, compiles, fetches and builds the page
//! (ADR-0004 D14 "Convenience").

use std::collections::HashMap;

use jiff::tz::TimeZone;
use serde::Serialize;
use sqlx::postgres::PgRow;
use sqlx::{Postgres, QueryBuilder, Row};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::page::{Group, GroupedPage, Page};
use wrapt_core::principal::Principal;
use wrapt_core::query::{Filter, QueryRequest};
use wrapt_core::time::{Date, Timestamp};
use wrapt_db::{DbError, Tx};
use wrapt_graph::{Graph, ResolveState};

use super::compile::{
    ID_COLUMN, KEY_COLUMN_PREFIX, QueryEnv, ResolvedRefs, compile_list, compile_total, group_sel,
    internal,
};
use super::cursor::{self, KeyValue, Position};
use super::group::{COUNT_COLUMN, GROUP_COLUMN, compile_groups};
use super::registry::{FieldRegistry, FieldType};
use super::validate::{ValidSort, ValidatedQuery};
use crate::ApiError;

/// What a collection query returns: a [`Page`], or a [`GroupedPage`] when the request has
/// `group_by`. It serializes as the bare page or grouped page; the schema is a `oneOf`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(untagged)]
pub enum QueryResult<T> {
    /// A flat page.
    Page(Page<T>),
    /// Groups, each with its own items and cursor.
    Grouped(GroupedPage<T>),
}

/// The per-request inputs of [`run`] besides the query: the principal the visibility predicate
/// applies to, the user `@me` stands for and the clock's `now`.
#[derive(Debug, Clone, Copy)]
pub struct RunInputs<'a> {
    /// Whose permissions apply.
    pub principal: &'a Principal,
    /// The user `@me` resolves to.
    pub me: UserId,
    /// The current instant, for relative dates.
    pub now: Timestamp,
}

/// Optional module inputs for [`run_with`]. Existing callers of [`run`] use these defaults.
#[derive(Debug, Clone, Copy, Default)]
pub struct RunOptions<'a> {
    /// The viewer's zone for relative values; UTC when absent.
    pub zone: Option<&'a TimeZone>,
    /// The module's own filter, ANDed with the request's and validated with a separate budget.
    pub base_filter: Option<&'a Filter>,
}

/// The project inputs of [`run_in_project`] (ADR-0112). The default adds nothing, which is what
/// [`run_with`] uses, so the compiled text stays the pre-project one.
#[derive(Debug, Clone, Copy, Default)]
pub struct RunProject<'a> {
    /// Where the module's table keeps the project; applies to the rows, the total and every
    /// `{visible:alias}` expansion.
    pub term: wrapt_authz::ProjectTerm<'a>,
    /// One named project to restrict the rows to: `(id, include rows with no project)`.
    pub only: Option<(uuid::Uuid, bool)>,
}

/// Reads the cursor value of one column as a field of type `ty` has it.
fn read_key(row: &PgRow, column: &str, ty: FieldType) -> Result<KeyValue, sqlx::Error> {
    fn of<T>(v: Option<T>, f: impl FnOnce(T) -> KeyValue) -> KeyValue {
        v.map_or(KeyValue::Null, f)
    }
    Ok(match ty {
        FieldType::Text | FieldType::Enum(_) => {
            of(row.try_get::<Option<String>, _>(column)?, KeyValue::Text)
        }
        FieldType::Number => of(row.try_get::<Option<i64>, _>(column)?, KeyValue::Int),
        FieldType::Decimal => of(row.try_get::<Option<String>, _>(column)?, KeyValue::Decimal),
        FieldType::Date => of(row.try_get::<Option<Date>, _>(column)?, KeyValue::Date),
        FieldType::Instant => of(
            row.try_get::<Option<Timestamp>, _>(column)?,
            KeyValue::Instant,
        ),
        FieldType::User | FieldType::Id => {
            of(row.try_get::<Option<Uuid>, _>(column)?, KeyValue::Uuid)
        }
        FieldType::Ref { .. } | FieldType::TextArray | FieldType::Bool => {
            return Err(sqlx::Error::Decode(
                "a field of this type has no cursor value".into(),
            ));
        }
    })
}

/// The position of `row`: its sort values and its id.
fn position_of(row: &PgRow, sort: &[ValidSort]) -> Result<Position, sqlx::Error> {
    let values = sort
        .iter()
        .enumerate()
        .map(|(i, s)| read_key(row, &format!("{KEY_COLUMN_PREFIX}{i}"), s.field.ty))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Position {
        values,
        id: row.try_get(ID_COLUMN)?,
    })
}

fn db(e: sqlx::Error) -> ApiError {
    ApiError::from(DbError::from(e))
}

/// Which resolved states are a readable target for a ref condition: `Active` and `Archived`
/// (the entity itself) and `Merged` (the survivor, whose id the resolution carries). `Deleted`
/// (a tombstone), `Restricted` and `Unavailable` are unresolvable, so they look alike to the
/// caller.
const fn readable(state: ResolveState) -> bool {
    matches!(
        state,
        ResolveState::Active | ResolveState::Archived | ResolveState::Merged
    )
}

async fn resolve_refs(
    tx: &mut Tx,
    graph: &Graph,
    principal: &Principal,
    q: &ValidatedQuery,
) -> Result<ResolvedRefs, ApiError> {
    if q.refs.is_empty() {
        return Ok(HashMap::new());
    }
    let resolutions = graph.resolve(tx, principal, &q.refs).await?;
    Ok(resolutions
        .into_iter()
        .map(|r| {
            let id = if readable(r.state) { r.id } else { None };
            (r.reference, id)
        })
        .collect())
}

/// Validates `request` against `registry`, resolves its refs for the principal, compiles it, runs it
/// on `tx` and builds the answer.
///
/// * `select` is the caller's static select list, written with the registry's alias (for example
///   `"w.id, w.title, w.status"`); its columns need distinct names. `map_row` turns one row into
///   an item.
/// * Refs (ref fields and `linked` targets) are resolved with [`Graph::resolve`] for the principal.
///   A ref is a readable target when it resolves to `Active` or `Archived`, or to `Merged` (then
///   the survivor's id is used); `Deleted`, `Restricted` and `Unavailable` all count as
///   unresolvable, so an unreadable ref behaves exactly like an unknown one.
/// * A flat query returns [`QueryResult::Page`] with `next_cursor` set when more rows follow the
///   page, and `total` (capped at 10,000) when `include_total` is set. A query with `group_by`
///   returns [`QueryResult::Grouped`]: one [`Group`] per non-empty group, in the enum's
///   declaration order or by value (nulls last), each with its `count` (the whole group's, also
///   in "load more"), its first `per_group_limit` items and its own `next_cursor`.
///
/// # Errors
/// `400 invalid_query` for a request that does not validate, an unknown link kind or a bad cursor;
/// `400 cursor_mismatch` for a cursor of another query; database and graph errors as for any
/// [`ApiError`].
pub async fn run<T, F>(
    tx: &mut Tx,
    graph: &Graph,
    registry: &FieldRegistry,
    request: &QueryRequest,
    inputs: &RunInputs<'_>,
    select: &'static str,
    map_row: F,
) -> Result<QueryResult<T>, ApiError>
where
    F: FnMut(&PgRow) -> Result<T, sqlx::Error>,
{
    run_with(
        tx,
        graph,
        registry,
        request,
        inputs,
        RunOptions::default(),
        select,
        map_row,
    )
    .await
}

/// Runs a collection query with the module's optional base filter and the viewer's zone.
/// See [`run`] for row mapping, visibility, ref resolution and pagination.
///
/// # Errors
/// As [`run`]; an invalid base filter is a `500 internal` programming error.
#[allow(clippy::too_many_arguments)]
pub async fn run_with<T, F>(
    tx: &mut Tx,
    graph: &Graph,
    registry: &FieldRegistry,
    request: &QueryRequest,
    inputs: &RunInputs<'_>,
    options: RunOptions<'_>,
    select: &'static str,
    map_row: F,
) -> Result<QueryResult<T>, ApiError>
where
    F: FnMut(&PgRow) -> Result<T, sqlx::Error>,
{
    run_in_project(
        tx,
        graph,
        registry,
        request,
        inputs,
        options,
        RunProject::default(),
        select,
        map_row,
    )
    .await
}

/// [`run_with`] for a module whose table has a project column (ADR-0112): the project term goes
/// into the visibility predicate of the rows, the total and every nested `{visible:alias}`
/// expansion, and `project.only` restricts the rows to one named project.
///
/// # Errors
/// As [`run_with`].
#[allow(clippy::too_many_arguments)]
pub async fn run_in_project<T, F>(
    tx: &mut Tx,
    graph: &Graph,
    registry: &FieldRegistry,
    request: &QueryRequest,
    inputs: &RunInputs<'_>,
    options: RunOptions<'_>,
    project: RunProject<'_>,
    select: &'static str,
    mut map_row: F,
) -> Result<QueryResult<T>, ApiError>
where
    F: FnMut(&PgRow) -> Result<T, sqlx::Error>,
{
    let q = registry.validate_with(request, options.base_filter, inputs.me)?;
    let refs = resolve_refs(tx, graph, inputs.principal, &q).await?;
    let mut env = QueryEnv::new(inputs.principal, graph.registry(), inputs.now, &refs);
    if let Some(zone) = options.zone {
        env = env.with_zone(zone);
    }
    env = match project.only {
        Some((id, unassigned)) => env.with_project_only(project.term, id, unassigned),
        None => env.with_project(project.term),
    };
    if q.group_by.is_some() {
        let qb = compile_groups(registry, &q, &env, select)?;
        let rows = fetch(tx, qb).await?;
        return build_groups(&q, &rows, &mut map_row).map(QueryResult::Grouped);
    }
    let qb = compile_list(registry, &q, &env, select)?;
    let rows = fetch(tx, qb).await?;
    let mut page = build_page(&q, &rows, &mut map_row)?;
    if q.include_total {
        let mut total = compile_total(registry, &q, &env)?;
        let count: i64 = total
            .build_query_scalar()
            .fetch_one(&mut **tx)
            .await
            .map_err(db)?;
        page = page.with_total(u64::try_from(count).unwrap_or(0));
    }
    Ok(QueryResult::Page(page))
}

async fn fetch(tx: &mut Tx, mut qb: QueryBuilder<Postgres>) -> Result<Vec<PgRow>, ApiError> {
    qb.build().fetch_all(&mut **tx).await.map_err(db)
}

/// Builds a flat page from the rows of [`compile_list`]: the first `limit` rows are the items;
/// an extra row means more follow, and the cursor continues after the last item.
///
/// # Errors
/// A database error when a row cannot be read.
pub fn build_page<T, F>(
    q: &ValidatedQuery,
    rows: &[PgRow],
    map_row: &mut F,
) -> Result<Page<T>, ApiError>
where
    F: FnMut(&PgRow) -> Result<T, sqlx::Error>,
{
    let limit = usize::from(q.limit.get());
    let kept = &rows[..rows.len().min(limit)];
    let items = kept
        .iter()
        .map(&mut *map_row)
        .collect::<Result<Vec<_>, _>>()
        .map_err(db)?;
    let next_cursor = match (rows.len() > limit, kept.last()) {
        (true, Some(last)) => {
            let position = position_of(last, &q.sort).map_err(db)?;
            Some(cursor::encode(q, None, &position))
        }
        _ => None,
    };
    Ok(Page::new(items, next_cursor))
}

/// Gives the open group its cursor when it overflowed: it continues after the group's last item.
fn close_group<T>(
    q: &ValidatedQuery,
    field: &str,
    group: Option<&mut Group<T>>,
    key: Option<&KeyValue>,
    overflow: bool,
    last: Option<&PgRow>,
) -> Result<(), ApiError> {
    if let (true, Some(group), Some(key), Some(last)) = (overflow, group, key, last) {
        let position = position_of(last, &q.sort).map_err(db)?;
        group.next_cursor = Some(cursor::encode(q, Some(group_sel(field, key)), &position));
    }
    Ok(())
}

/// Builds the groups from the rows of [`compile_groups`], which arrive grouped and in group order.
///
/// # Errors
/// A database error when a row cannot be read.
pub fn build_groups<T, F>(
    q: &ValidatedQuery,
    rows: &[PgRow],
    map_row: &mut F,
) -> Result<GroupedPage<T>, ApiError>
where
    F: FnMut(&PgRow) -> Result<T, sqlx::Error>,
{
    let Some(g) = &q.group_by else {
        return Err(internal("build_groups without group_by"));
    };
    let per_group = usize::from(g.per_group_limit.get());
    let field = g.field.name;
    let mut groups: Vec<Group<T>> = Vec::new();
    let mut open_key: Option<KeyValue> = None;
    let mut overflow = false;
    let mut last: Option<&PgRow> = None;
    for row in rows {
        let key = read_key(row, GROUP_COLUMN, g.field.group_key_type()).map_err(db)?;
        if open_key.as_ref() != Some(&key) {
            close_group(
                q,
                field,
                groups.last_mut(),
                open_key.as_ref(),
                overflow,
                last,
            )?;
            let count: i64 = row.try_get(COUNT_COLUMN).map_err(db)?;
            groups.push(Group {
                key: key.to_json(),
                count: u64::try_from(count).unwrap_or(0),
                items: Vec::new(),
                next_cursor: None,
            });
            open_key = Some(key);
            overflow = false;
            last = None;
        }
        let Some(group) = groups.last_mut() else {
            return Err(internal("a group row without a group"));
        };
        if group.items.len() >= per_group {
            overflow = true;
            continue;
        }
        group.items.push(map_row(row).map_err(db)?);
        last = Some(row);
    }
    close_group(
        q,
        field,
        groups.last_mut(),
        open_key.as_ref(),
        overflow,
        last,
    )?;
    Ok(GroupedPage { groups })
}
