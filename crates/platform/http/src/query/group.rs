//! Grouped lists and board columns (ADR-0004 D14 "Grouping").
//!
//! One statement computes every group: a subquery adds `count(*) OVER (PARTITION BY g)` and
//! `row_number() OVER (PARTITION BY g ORDER BY <sort>, id)` to the filtered rows, and the outer
//! query keeps `row_number <= per_group_limit + 1`. The extra row only says that the group has
//! more; the group's `next_cursor` continues after its last kept row.
//!
//! "Load more" in a column sends `group_by.group_key` (JSON `null` selects the null group) and the
//! cursor that group returned. The group's rows are then selected in the subquery, so its count is
//! still the whole group's, and the keyset applies in the outer query to the `__k<i>` and `__id`
//! columns; the result is one group.
//!
//! Groups come in the enum's declaration order (`array_position`), otherwise by value, nulls last.

use sqlx::{Postgres, QueryBuilder};

use super::compile::{Compiler, ID_COLUMN, QueryEnv, group_sel, internal};
use super::cursor::{self, KeyValue, invalid_query};
use super::registry::{FieldRegistry, FieldType};
use super::validate::{Typed, ValidGroupBy, ValidatedQuery};
use crate::ApiError;

/// The column holding a row's group value.
pub const GROUP_COLUMN: &str = "__g";
/// The column holding the size of the row's group.
pub const COUNT_COLUMN: &str = "__count";
/// The column holding the row's position within its group.
pub const ROW_COLUMN: &str = "__rn";

/// The key of the group `q` selects, as a cursor value: `None` when the query selects no group.
pub(super) fn selected_key(g: &ValidGroupBy) -> Result<Option<KeyValue>, ApiError> {
    match &g.group_key {
        None => Ok(None),
        Some(None) => Ok(Some(KeyValue::Null)),
        Some(Some(typed)) => KeyValue::from_typed(typed)
            .map(Some)
            .ok_or_else(|| internal("a group key that is not a plain value")),
    }
}

fn bind_group_key(c: &mut Compiler<'_>, ty: FieldType, key: &Typed) -> Result<(), ApiError> {
    match (ty, key) {
        (_, Typed::Text(s)) => {
            c.qb.push_bind(s.clone());
        }
        (_, Typed::Int(n)) => {
            c.qb.push_bind(*n);
        }
        (_, Typed::Date(d)) => {
            c.qb.push_bind(*d);
        }
        (_, Typed::User(u)) => {
            c.qb.push_bind(u.as_uuid());
        }
        (_, Typed::Id(u)) => {
            c.qb.push_bind(*u);
        }
        _ => return Err(internal("a group key that is not a plain value")),
    }
    Ok(())
}

/// Compiles a grouped query; the page size is `group_by.per_group_limit`.
///
/// The outer query returns the select list's columns plus `__g` (the group value), `__count`,
/// `__rn` (the 1-based position in the group), `__k<i>` and `__id`.
///
/// # Errors
/// As [`super::compile_list`]; also `invalid_query` for a cursor without `group_key` (a group's
/// cursor continues that group only).
pub fn compile_groups(
    registry: &FieldRegistry,
    q: &ValidatedQuery,
    env: &QueryEnv<'_>,
    select: &'static str,
) -> Result<QueryBuilder<Postgres>, ApiError> {
    let Some(g) = &q.group_by else {
        return Err(internal("compile_groups without group_by"));
    };
    let key = selected_key(g)?;
    let position = match (&key, &q.cursor) {
        (None, Some(_)) => {
            return Err(invalid_query(
                "/cursor",
                "a cursor in a grouped query continues one group: give `group_by.group_key` too",
            ));
        }
        (Some(key), _) => cursor::decode(q, Some(group_sel(g.field.name, key)))?,
        (None, None) => None,
    };
    let source = g.field.group_source;
    let group_expr = if source.is_some() {
        "__gv.v"
    } else {
        g.field.sql
    };
    let per_group = g.per_group_limit.get();

    let mut c = Compiler::new(registry, q, env, format!("SELECT * FROM (SELECT {select}"));
    c.qb.push(format!(", {group_expr} AS {GROUP_COLUMN}"));
    if source.is_some_and(|s| s.ordered) {
        c.qb.push(", __gv.o AS __go");
    }
    c.push_cursor_columns();
    c.qb.push(format!(
        ", count(*) OVER (PARTITION BY {group_expr}) AS {COUNT_COLUMN}, \
         row_number() OVER (PARTITION BY {group_expr} ORDER BY "
    ));
    let keys = c.table_keys();
    c.push_sort_terms(&keys, registry.id_column());
    c.qb.push(format!(") AS {ROW_COLUMN}"));
    c.push_from();
    if let Some(source) = source {
        c.qb.push(" LEFT JOIN LATERAL ");
        c.expand_expression(source.sql)?;
        c.qb.push(" __gv ON TRUE");
    }
    c.push_where()?;
    match &g.group_key {
        None => {}
        Some(None) => {
            c.qb.push(format!(" AND {group_expr} IS NULL"));
        }
        Some(Some(typed)) => {
            c.qb.push(format!(" AND {group_expr} = "));
            bind_group_key(&mut c, g.field.group_key_type(), typed)?;
        }
    }
    c.qb.push(") __grouped WHERE ");
    if key.is_some() {
        // one group: the keyset over the cursor columns, in the group's own order
        c.qb.push("TRUE");
        if let Some(position) = &position {
            let keys = c.subquery_keys();
            c.push_keyset(&keys, ID_COLUMN, position);
        }
        c.qb.push(format!(" ORDER BY {ROW_COLUMN} ASC"));
        c.push_limit(per_group);
    } else {
        c.qb.push(format!("{ROW_COLUMN} <= "));
        c.qb.push_bind(i64::from(per_group) + 1);
        c.qb.push(" ORDER BY ");
        if let FieldType::Enum(values) = g.field.group_key_type() {
            c.qb.push("array_position(");
            c.qb.push_bind(
                values
                    .iter()
                    .map(|v| (*v).to_owned())
                    .collect::<Vec<String>>(),
            );
            c.qb.push(format!("::text[], {GROUP_COLUMN}) NULLS LAST"));
        } else if source.is_some_and(|s| s.ordered) {
            c.qb.push("__go ASC NULLS LAST");
        } else {
            c.qb.push(format!("{GROUP_COLUMN} ASC NULLS LAST"));
        }
        if source.is_some() {
            c.qb.push(format!(", {GROUP_COLUMN} ASC NULLS LAST"));
        }
        c.qb.push(format!(", {ROW_COLUMN} ASC"));
    }
    Ok(c.qb)
}
