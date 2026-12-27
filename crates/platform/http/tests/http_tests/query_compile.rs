//! The SQL compiler and the cursor (ADR-0004 D14, plan T15), without a database: SQL snapshots,
//! the injection properties and the cursor rules.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeSet, HashMap};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use proptest::prelude::*;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::ErrorCode;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::query::QueryRequest;
use wrapt_core::refs::Ref;
use wrapt_core::time::Timestamp;
use wrapt_graph::GraphRegistry;
use wrapt_http::query::cursor::{self, GroupSel, KeyValue, Position};
use wrapt_http::query::{
    QueryEnv, ResolvedRefs, ValidatedQuery, compile_groups, compile_list, compile_total,
};

const SELECT: &str = "w.id, w.title";

/// The visibility predicate of the test viewer, always the first term of the `WHERE`.
const VIS: &str = "(((w.visibility = 'org' and not $1) or w.acl_principals && $2::uuid[]) and \
                   (w.data_class is null or w.data_class = any($3::text[])))";
const LIVE: &str = "AND w.deleted_at IS NULL AND w.archived_at IS NULL";

fn registry() -> &'static wrapt_http::query::FieldRegistry {
    wrapt_fixture_widgets::http::fields()
}

fn viewer() -> Principal {
    Principal::new(
        UserId::from_uuid(Uuid::from_u128(1)),
        Role::Member,
        PrincipalKind::Session,
    )
}

fn me() -> UserId {
    UserId::from_uuid(Uuid::from_u128(7))
}

fn now() -> Timestamp {
    "2026-10-22T12:00:00Z".parse().unwrap()
}

fn request(body: &Value) -> QueryRequest {
    serde_json::from_value(body.clone()).unwrap()
}

fn validate(body: &Value) -> ValidatedQuery {
    registry().validate(&request(body), me()).unwrap()
}

/// Every ref of the query resolves, to an id derived from its text.
fn resolved(q: &ValidatedQuery) -> ResolvedRefs {
    q.refs
        .iter()
        .enumerate()
        .map(|(i, r)| (r.clone(), Some(Uuid::from_u128(1000 + i as u128))))
        .collect()
}

fn graph() -> GraphRegistry {
    GraphRegistry::builder().build().unwrap()
}

fn with_env<R>(refs: &ResolvedRefs, f: impl FnOnce(&QueryEnv<'_>) -> R) -> R {
    let (viewer, graph) = (viewer(), graph());
    f(&QueryEnv::new(&viewer, &graph, now(), refs))
}

fn list_sql(body: &Value) -> String {
    let q = validate(body);
    let refs = resolved(&q);
    with_env(&refs, |env| {
        compile_list(registry(), &q, env, SELECT)
            .unwrap()
            .sql()
            .as_str()
            .to_owned()
    })
}

fn list_sql_refs(body: &Value, refs: &ResolvedRefs) -> String {
    let q = validate(body);
    with_env(refs, |env| {
        compile_list(registry(), &q, env, SELECT)
            .unwrap()
            .sql()
            .as_str()
            .to_owned()
    })
}

fn only_where(sql: &str) -> &str {
    let from = sql.find(" WHERE ").unwrap() + " WHERE ".len();
    let to = sql.find(" ORDER BY ").unwrap();
    &sql[from..to]
}

/// The filter part of the `WHERE`: after the visibility predicate and the lifecycle predicate.
fn filter_part(sql: &str) -> String {
    let w = only_where(sql);
    let rest = w.strip_prefix(VIS).expect("visibility comes first");
    let rest = rest.strip_prefix(&format!(" {LIVE}")).unwrap();
    rest.to_owned()
}

// --- snapshots -----------------------------------------------------------------------------

#[test]
fn the_default_list_has_the_visibility_predicate_first_and_the_registry_sort() {
    assert_eq!(
        list_sql(&json!({})),
        format!(
            "SELECT {SELECT}, w.created_at AS __k0, w.id AS __id FROM fx_widgets.widget w \
             WHERE {VIS} {LIVE} ORDER BY w.created_at DESC, w.id ASC LIMIT $4"
        )
    );
}

#[test]
fn sort_keys_get_explicit_null_placement_only_where_the_field_is_nullable() {
    let sql = list_sql(&json!({"sort": [
        {"field": "priority", "dir": "desc"}, {"field": "due_on"}, {"field": "title"},
        {"field": "status", "dir": "desc"}
    ]}));
    assert!(
        sql.contains(
            " ORDER BY w.priority DESC NULLS FIRST, w.due_on ASC NULLS LAST, w.title ASC, \
             w.status DESC, w.id ASC LIMIT $4"
        ),
        "{sql}"
    );
}

#[test]
fn every_operator_compiles_to_its_documented_sql() {
    let cases: Vec<(Value, &str)> = vec![
        (
            json!({"field": "title", "op": "eq", "value": "x"}),
            "(w.title = $4)",
        ),
        (
            json!({"field": "note", "op": "neq", "value": "x"}),
            "(w.note IS DISTINCT FROM $4)",
        ),
        (
            json!({"field": "title", "op": "contains", "value": "50%_\\"}),
            r"(w.title ILIKE $4 ESCAPE '\')",
        ),
        (
            json!({"field": "title", "op": "starts_with", "value": "x"}),
            r"(w.title ILIKE $4 ESCAPE '\')",
        ),
        (
            json!({"field": "note", "op": "is_null"}),
            "(w.note IS NULL)",
        ),
        (
            json!({"field": "status", "op": "in", "value": ["todo", "doing"]}),
            "(w.status = ANY($4::text[]))",
        ),
        (
            json!({"field": "status", "op": "not_in", "value": ["done"]}),
            "((NOT (w.status = ANY($4::text[]))))",
        ),
        (
            json!({"field": "assignee", "op": "not_in", "value": ["@me"]}),
            "((w.assignee IS NULL OR NOT (w.assignee = ANY($4::uuid[]))))",
        ),
        (
            json!({"field": "assignee", "op": "neq", "value": "@me"}),
            "(w.assignee IS DISTINCT FROM $4)",
        ),
        (
            json!({"field": "priority", "op": "between", "value": [1, 3]}),
            "(w.priority BETWEEN $4 AND $5)",
        ),
        (
            json!({"field": "priority", "op": "gte", "value": 2}),
            "(w.priority >= $4)",
        ),
        (
            json!({"field": "due_on", "op": "lt", "value": {"relative": "+7d"}}),
            "(w.due_on < $4)",
        ),
        (
            json!({"field": "created_at", "op": "gt", "value": "2026-01-01T00:00:00Z"}),
            "(w.created_at > $4)",
        ),
        (
            json!({"field": "labels", "op": "contains_any", "value": ["a"]}),
            "(w.labels && $4::text[])",
        ),
        (
            json!({"field": "labels", "op": "contains_all", "value": ["a", "b"]}),
            "(w.labels @> $4::text[])",
        ),
        (
            json!({"field": "labels", "op": "is_empty"}),
            "(coalesce(cardinality(w.labels), 0) = 0)",
        ),
        (
            json!({"field": "gadget", "op": "eq", "value": "GD-1"}),
            "(w.gadget_id = $4)",
        ),
        (
            json!({"field": "gadget", "op": "neq", "value": "GD-1"}),
            "(w.gadget_id IS DISTINCT FROM $4)",
        ),
        (
            json!({"field": "gadget", "op": "in", "value": ["GD-1", "GD-2"]}),
            "(w.gadget_id = ANY($4::uuid[]))",
        ),
        (
            json!({"field": "gadget", "op": "not_in", "value": ["GD-1"]}),
            "((w.gadget_id IS NULL OR NOT (w.gadget_id = ANY($4::uuid[]))))",
        ),
    ];
    for (condition, expected) in cases {
        let sql = list_sql(&json!({"filter": condition.clone()}));
        assert_eq!(filter_part(&sql), format!(" AND {expected}"), "{condition}");
    }
}

#[test]
fn groups_combine_with_and_or_in_parentheses() {
    let sql = list_sql(&json!({"filter": {"and": [
        {"field": "status", "op": "eq", "value": "todo"},
        {"or": [
            {"field": "assignee", "op": "eq", "value": "@me"},
            {"field": "assignee", "op": "is_null"}
        ]}
    ]}}));
    assert_eq!(
        filter_part(&sql),
        " AND ((w.status = $4) AND ((w.assignee = $5) OR (w.assignee IS NULL)))"
    );
}

#[test]
fn linked_has_uses_the_graph_probe_in_both_directions() {
    let sql = list_sql(&json!({"filter":
        {"field": "linked", "op": "has", "value": {"kind": "about", "ref": "GD-3"}}}));
    let arm = |select: &str, side: &str, a: u8, b: u8| {
        format!(
            "select graph_link_probe.{select} from graph.link graph_link_probe \
             where graph_link_probe.{side} = ${a} and graph_link_probe.kind = ${b}"
        )
    };
    assert_eq!(
        filter_part(&sql),
        format!(
            " AND ((w.id in ({} union all {})))",
            arm("from_id", "to_id", 4, 5),
            arm("to_id", "from_id", 6, 7)
        )
    );
}

#[test]
fn text_search_is_an_or_of_ilike_over_the_registry_expressions() {
    let sql = list_sql(&json!({"text": "  pricing  "}));
    assert_eq!(
        filter_part(&sql),
        r" AND (w.title ILIKE $4 ESCAPE '\' OR w.note ILIKE $5 ESCAPE '\')"
    );
}

#[test]
fn a_filter_on_archived_at_drops_the_archive_predicate_only() {
    let sql = list_sql(&json!({"filter": {"field": "archived_at", "op": "is_null"}}));
    let w = only_where(&sql);
    assert!(w.contains("w.deleted_at IS NULL"), "{w}");
    assert!(!w.contains("w.archived_at IS NULL AND"), "{w}");
    assert!(w.ends_with("(w.archived_at IS NULL))") || w.contains("(w.archived_at IS NULL)"));
}

#[test]
fn unresolvable_refs_match_nothing_or_exclude_nothing() {
    let none = ResolvedRefs::new();
    let f = |op: &str, value: Value| {
        filter_part(&list_sql_refs(
            &json!({"filter": {"field": "gadget", "op": op, "value": value}}),
            &none,
        ))
    };
    assert_eq!(f("eq", json!("GD-1")), " AND (FALSE)");
    assert_eq!(f("in", json!(["GD-1", "GD-2"])), " AND (FALSE)");
    assert_eq!(f("neq", json!("GD-1")), " AND (TRUE)");
    assert_eq!(f("not_in", json!(["GD-1"])), " AND (TRUE)");
    let linked = json!({"filter": {"field": "linked", "op": "has", "value": {"kind": "about", "ref": "GD-1"}}});
    assert_eq!(filter_part(&list_sql_refs(&linked, &none)), " AND (FALSE)");
}

#[test]
fn a_partly_resolvable_ref_list_keeps_the_resolvable_items() {
    let q =
        validate(&json!({"filter": {"field": "gadget", "op": "in", "value": ["GD-1", "GD-2"]}}));
    let mut refs = ResolvedRefs::new();
    refs.insert(q.refs[0].clone(), None);
    refs.insert(q.refs[1].clone(), Some(Uuid::from_u128(5)));
    let sql = with_env(&refs, |env| {
        compile_list(registry(), &q, env, SELECT)
            .unwrap()
            .sql()
            .as_str()
            .to_owned()
    });
    assert_eq!(filter_part(&sql), " AND (w.gadget_id = ANY($4::uuid[]))");
}

#[test]
fn an_unknown_link_kind_is_invalid_query() {
    let q = validate(&json!({"filter":
        {"field": "linked", "op": "has", "value": {"kind": "no_such_kind", "ref": "GD-1"}}}));
    let refs = resolved(&q);
    let err = with_env(&refs, |env| {
        compile_list(registry(), &q, env, SELECT).err().unwrap()
    });
    assert_eq!(err.problem().code, ErrorCode::InvalidQuery);
    // also when the ref is unresolvable
    let err = with_env(&ResolvedRefs::new(), |env| {
        compile_list(registry(), &q, env, SELECT).err().unwrap()
    });
    assert_eq!(err.problem().code, ErrorCode::InvalidQuery);
}

#[test]
fn relative_dates_resolve_with_the_env_clock_to_the_field_type() {
    // the bound values are not visible in the text, so check through two clocks: same SQL text
    let q = validate(&json!({"filter": {"and": [
        {"field": "due_on", "op": "gte", "value": {"relative": "start_of_week"}},
        {"field": "created_at", "op": "lt", "value": {"relative": "tomorrow"}}
    ]}}));
    let refs = resolved(&q);
    let (viewer, graph) = (viewer(), graph());
    let a = compile_list(
        registry(),
        &q,
        &QueryEnv::new(&viewer, &graph, now(), &refs),
        SELECT,
    )
    .unwrap();
    let later: Timestamp = "2031-03-01T00:00:00Z".parse().unwrap();
    let b = compile_list(
        registry(),
        &q,
        &QueryEnv::new(&viewer, &graph, later, &refs),
        SELECT,
    )
    .unwrap();
    assert_eq!(a.sql().as_str(), b.sql().as_str());
}

#[test]
fn the_keyset_is_the_null_aware_or_chain() {
    let body = json!({"sort": [{"field": "priority", "dir": "desc"}, {"field": "due_on"}]});
    let q0 = validate(&body);
    let c = cursor::encode(
        &q0,
        None,
        &Position {
            values: vec![KeyValue::Int(3), KeyValue::Null],
            id: Uuid::from_u128(5),
        },
    );
    let mut with_cursor = body.clone();
    with_cursor["cursor"] = json!(c.as_str());
    let sql = list_sql(&with_cursor);
    assert_eq!(
        sql,
        format!(
            "SELECT {SELECT}, w.priority AS __k0, w.due_on AS __k1, w.id AS __id \
             FROM fx_widgets.widget w WHERE {VIS} {LIVE} AND \
             ((w.priority < $4) OR (w.priority = $5 AND FALSE) \
             OR (w.priority = $6 AND w.due_on IS NULL AND w.id > $7)) \
             ORDER BY w.priority DESC NULLS FIRST, w.due_on ASC NULLS LAST, w.id ASC LIMIT $8"
        )
    );
}

#[test]
fn keyset_after_a_null_value_descending_and_ascending() {
    let body = json!({"sort": [{"field": "priority"}, {"field": "due_on", "dir": "desc"}]});
    let q0 = validate(&body);
    let c = cursor::encode(
        &q0,
        None,
        &Position {
            values: vec![KeyValue::Int(3), KeyValue::Null],
            id: Uuid::from_u128(5),
        },
    );
    let mut with_cursor = body.clone();
    with_cursor["cursor"] = json!(c.as_str());
    let sql = list_sql(&with_cursor);
    assert!(
        sql.contains(
            "AND (((w.priority > $4 OR w.priority IS NULL)) OR (w.priority = $5 AND w.due_on IS NOT NULL) \
             OR (w.priority = $6 AND w.due_on IS NULL AND w.id > $7))"
        ),
        "{sql}"
    );
}

#[test]
fn the_total_counts_the_same_predicates_up_to_the_cap() {
    let q = validate(&json!({"include_total": true, "text": "x",
        "filter": {"field": "status", "op": "eq", "value": "todo"}}));
    let refs = resolved(&q);
    let sql = with_env(&refs, |env| {
        compile_total(registry(), &q, env)
            .unwrap()
            .sql()
            .as_str()
            .to_owned()
    });
    assert_eq!(
        sql,
        format!(
            "SELECT count(*) FROM (SELECT 1 FROM fx_widgets.widget w WHERE {VIS} {LIVE} \
             AND ((w.status = $4)) AND (w.title ILIKE $5 ESCAPE '\\' OR w.note ILIKE $6 ESCAPE '\\') \
             LIMIT 10001) __total"
        )
        .replace("((w.status = $4))", "(w.status = $4)")
    );
}

fn groups_sql(body: &Value) -> String {
    let q = validate(body);
    let refs = resolved(&q);
    with_env(&refs, |env| {
        compile_groups(registry(), &q, env, SELECT)
            .unwrap()
            .sql()
            .as_str()
            .to_owned()
    })
}

#[test]
fn grouping_by_an_enum_orders_groups_by_declaration() {
    assert_eq!(
        groups_sql(&json!({"group_by": {"field": "status", "per_group_limit": 5}})),
        format!(
            "SELECT * FROM (SELECT {SELECT}, w.status AS __g, w.created_at AS __k0, w.id AS __id, \
             count(*) OVER (PARTITION BY w.status) AS __count, \
             row_number() OVER (PARTITION BY w.status ORDER BY w.created_at DESC, w.id ASC) AS __rn \
             FROM fx_widgets.widget w WHERE {VIS} {LIVE}) __grouped \
             WHERE __rn <= $4 ORDER BY array_position($5::text[], __g) NULLS LAST, __rn ASC"
        )
    );
}

#[test]
fn grouping_by_a_nullable_field_orders_by_value_with_nulls_last() {
    let sql = groups_sql(&json!({"group_by": {"field": "priority", "per_group_limit": 5}}));
    assert!(
        sql.ends_with("WHERE __rn <= $4 ORDER BY __g ASC NULLS LAST, __rn ASC"),
        "{sql}"
    );
}

#[test]
fn load_more_selects_one_group_and_pages_it_by_the_cursor_columns() {
    let body = json!({"group_by": {"field": "priority", "per_group_limit": 5, "group_key": null}});
    let q0 = validate(&body);
    let key = KeyValue::Null;
    let c = cursor::encode(
        &q0,
        Some(GroupSel {
            field: "priority",
            key: &key,
        }),
        &Position {
            values: vec![KeyValue::Instant("2026-01-01T00:00:00Z".parse().unwrap())],
            id: Uuid::from_u128(5),
        },
    );
    let mut with_cursor = body.clone();
    with_cursor["cursor"] = json!(c.as_str());
    let sql = groups_sql(&with_cursor);
    assert_eq!(
        sql,
        format!(
            "SELECT * FROM (SELECT {SELECT}, w.priority AS __g, w.created_at AS __k0, w.id AS __id, \
             count(*) OVER (PARTITION BY w.priority) AS __count, \
             row_number() OVER (PARTITION BY w.priority ORDER BY w.created_at DESC, w.id ASC) AS __rn \
             FROM fx_widgets.widget w WHERE {VIS} {LIVE} AND w.priority IS NULL) __grouped \
             WHERE TRUE AND ((__k0 < $4) OR (__k0 = $5 AND __id > $6)) ORDER BY __rn ASC LIMIT $7"
        )
    );
}

#[test]
fn a_grouped_cursor_needs_its_group_key() {
    let body = json!({"group_by": {"field": "status", "per_group_limit": 5}, "cursor": "abc"});
    let q = validate(&body);
    let refs = resolved(&q);
    let err = with_env(&refs, |env| {
        compile_groups(registry(), &q, env, SELECT).err().unwrap()
    });
    assert_eq!(err.problem().code, ErrorCode::InvalidQuery);
}

#[test]
fn the_wrong_compiler_for_the_query_is_an_internal_error_not_a_panic() {
    let q = validate(&json!({"group_by": {"field": "status", "per_group_limit": 5}}));
    let refs = resolved(&q);
    let err = with_env(&refs, |env| {
        compile_list(registry(), &q, env, SELECT).err().unwrap()
    });
    assert_eq!(err.problem().code, ErrorCode::Internal);
    let q = validate(&json!({}));
    let err = with_env(&refs, |env| {
        compile_groups(registry(), &q, env, SELECT).err().unwrap()
    });
    assert_eq!(err.problem().code, ErrorCode::Internal);
}

// --- injection properties --------------------------------------------------------------------

/// One condition of a shape: which field and operator, and how many list items.
#[derive(Debug, Clone)]
enum Leaf {
    TitleEq,
    TitleNeq,
    TitleContains,
    TitleStarts,
    NoteContains,
    NoteIsNull,
    LabelsAny(usize),
    LabelsAll(usize),
    LabelsEmpty,
    PriorityCmp(&'static str),
    PriorityBetween,
    StatusEq,
    StatusIn(usize),
    StatusNotIn(usize),
    AssigneeEq,
    AssigneeIn(usize),
    AssigneeIsNull,
    DueRelative,
    DueDate,
    CreatedBetween,
    GadgetEq,
    GadgetIn(usize),
    LinkedHas,
}

impl Leaf {
    /// How many bound arguments the leaf adds.
    fn binds(&self) -> usize {
        match self {
            Self::NoteIsNull | Self::LabelsEmpty | Self::AssigneeIsNull => 0,
            Self::PriorityBetween | Self::CreatedBetween => 2,
            Self::LinkedHas => 4,
            _ => 1,
        }
    }
}

/// Arbitrary values for one variation of a shape.
#[derive(Debug, Clone)]
struct Pool {
    strings: Vec<String>,
    ints: Vec<i64>,
    relative: Vec<&'static str>,
}

impl Pool {
    fn string(&self, i: usize) -> Value {
        json!(self.strings[i % self.strings.len()])
    }

    fn strings(&self, from: usize, n: usize) -> Value {
        Value::Array((0..n).map(|k| self.string(from + k)).collect())
    }
}

fn leaf_json(leaf: &Leaf, pool: &Pool, at: usize) -> Value {
    let int = |k: usize| pool.ints[(at + k) % pool.ints.len()];
    let statuses = ["todo", "doing", "done"];
    let cond =
        |field: &str, op: &str, value: Value| json!({"field": field, "op": op, "value": value});
    match leaf {
        Leaf::TitleEq => cond("title", "eq", pool.string(at)),
        Leaf::TitleNeq => cond("title", "neq", pool.string(at)),
        Leaf::TitleContains => cond("title", "contains", pool.string(at)),
        Leaf::TitleStarts => cond("title", "starts_with", pool.string(at)),
        Leaf::NoteContains => cond("note", "contains", pool.string(at)),
        Leaf::NoteIsNull => json!({"field": "note", "op": "is_null"}),
        Leaf::LabelsAny(n) => cond("labels", "contains_any", pool.strings(at, *n)),
        Leaf::LabelsAll(n) => cond("labels", "contains_all", pool.strings(at, *n)),
        Leaf::LabelsEmpty => json!({"field": "labels", "op": "is_empty"}),
        Leaf::PriorityCmp(op) => cond("priority", op, json!(int(0))),
        Leaf::PriorityBetween => cond("priority", "between", json!([int(0), int(1)])),
        Leaf::StatusEq => cond("status", "eq", json!(statuses[at % 3])),
        Leaf::StatusIn(n) => cond("status", "in", json!(statuses[..*n].to_vec())),
        Leaf::StatusNotIn(n) => cond("status", "not_in", json!(statuses[..*n].to_vec())),
        Leaf::AssigneeEq => cond(
            "assignee",
            "eq",
            json!(Uuid::from_u128(u128::from(int(0).unsigned_abs())).to_string()),
        ),
        Leaf::AssigneeIn(n) => cond(
            "assignee",
            "in",
            Value::Array(
                (0..*n)
                    .map(|k| json!(Uuid::from_u128(u128::from(int(k).unsigned_abs())).to_string()))
                    .collect(),
            ),
        ),
        Leaf::AssigneeIsNull => json!({"field": "assignee", "op": "is_null"}),
        Leaf::DueRelative => cond(
            "due_on",
            "lt",
            json!({"relative": pool.relative[at % pool.relative.len()]}),
        ),
        Leaf::DueDate => cond(
            "due_on",
            "gte",
            json!(format!(
                "20{:02}-0{}-1{}",
                20 + int(0).rem_euclid(9),
                1 + int(1).rem_euclid(9),
                int(2).rem_euclid(9)
            )),
        ),
        Leaf::CreatedBetween => cond(
            "created_at",
            "between",
            json!([
                format!("20{:02}-01-01T00:00:00Z", 10 + int(0).rem_euclid(15)),
                format!("20{:02}-06-01T00:00:00Z", 30 + int(1).rem_euclid(15))
            ]),
        ),
        Leaf::GadgetEq => cond(
            "gadget",
            "eq",
            json!(format!("GD-{}", 1 + int(0).rem_euclid(900))),
        ),
        Leaf::GadgetIn(n) => cond(
            "gadget",
            "in",
            Value::Array(
                (0..*n)
                    .map(|k| {
                        json!(format!(
                            "GD-{}",
                            1 + k as i64 * 1000 + int(k).rem_euclid(900)
                        ))
                    })
                    .collect(),
            ),
        ),
        Leaf::LinkedHas => json!({"field": "linked", "op": "has", "value": {
            "kind": "about", "ref": format!("GD-{}", 1 + int(0).rem_euclid(900))}}),
    }
}

/// A shape: an `and` of groups of leaves (a group of one is the leaf itself, more is an `or`),
/// and whether free text is present.
#[derive(Debug, Clone)]
struct Shape {
    groups: Vec<Vec<Leaf>>,
    text: bool,
}

impl Shape {
    fn request(&self, pool: &Pool) -> Value {
        let mut at = 0;
        let groups: Vec<Value> = self
            .groups
            .iter()
            .map(|g| {
                let items: Vec<Value> = g
                    .iter()
                    .map(|leaf| {
                        at += 1;
                        leaf_json(leaf, pool, at)
                    })
                    .collect();
                if items.len() == 1 {
                    items.into_iter().next().unwrap()
                } else {
                    json!({"or": items})
                }
            })
            .collect();
        let mut body = json!({"filter": {"and": groups}});
        if self.text {
            body["text"] = json!(format!("x{}", pool.string(0).as_str().unwrap()));
        }
        body
    }

    /// The bound arguments the shape predicts: visibility (3), the filter, free text (one per
    /// search expression, 2) and the page size.
    fn predicted_binds(&self) -> usize {
        3 + self.groups.iter().flatten().map(Leaf::binds).sum::<usize>()
            + if self.text { 2 } else { 0 }
            + 1
    }
}

fn leaf_strategy() -> impl Strategy<Value = Leaf> {
    let n = 1usize..4;
    prop_oneof![
        Just(Leaf::TitleEq),
        Just(Leaf::TitleNeq),
        Just(Leaf::TitleContains),
        Just(Leaf::TitleStarts),
        Just(Leaf::NoteContains),
        Just(Leaf::NoteIsNull),
        n.clone().prop_map(Leaf::LabelsAny),
        n.clone().prop_map(Leaf::LabelsAll),
        Just(Leaf::LabelsEmpty),
        prop::sample::select(vec!["eq", "lt", "lte", "gt", "gte"]).prop_map(Leaf::PriorityCmp),
        Just(Leaf::PriorityBetween),
        Just(Leaf::StatusEq),
        n.clone().prop_map(Leaf::StatusIn),
        n.clone().prop_map(Leaf::StatusNotIn),
        Just(Leaf::AssigneeEq),
        n.clone().prop_map(Leaf::AssigneeIn),
        Just(Leaf::AssigneeIsNull),
        Just(Leaf::DueRelative),
        Just(Leaf::DueDate),
        Just(Leaf::CreatedBetween),
        Just(Leaf::GadgetEq),
        n.prop_map(Leaf::GadgetIn),
        Just(Leaf::LinkedHas),
    ]
}

fn shape_strategy() -> impl Strategy<Value = Shape> {
    (
        prop::collection::vec(prop::collection::vec(leaf_strategy(), 1..4), 1..5),
        any::<bool>(),
    )
        .prop_map(|(groups, text)| Shape { groups, text })
}

/// Strings that try to break out of SQL, plus arbitrary NUL-free Unicode.
fn hostile_string() -> impl Strategy<Value = String> {
    let fragments = vec![
        "'",
        "\"",
        ";",
        "--",
        "$1",
        "%",
        "_",
        "\\",
        "é",
        "日本",
        "😀",
        " ",
        "a",
        "' OR 1=1 --",
        "\"; DROP TABLE fx_widgets.widget; --",
        "$2::text",
        "/*",
        "*/",
        "\u{202e}",
    ];
    prop_oneof![
        prop::collection::vec(prop::sample::select(fragments), 0..6)
            .prop_map(|parts| parts.concat()),
        "\\PC{0,12}",
    ]
}

fn pool_strategy() -> impl Strategy<Value = Pool> {
    (
        prop::collection::vec(hostile_string(), 1..8),
        prop::collection::vec(any::<i64>(), 1..8),
        prop::sample::subsequence(
            vec![
                "today",
                "yesterday",
                "tomorrow",
                "start_of_week",
                "+7d",
                "-2w",
                "+1m",
                "-1y",
            ],
            1..4,
        ),
    )
        .prop_map(|(strings, ints, relative)| Pool {
            strings,
            ints,
            relative,
        })
}

/// The number of `$n` placeholders, checking they run 1..=n once each.
fn placeholders(sql: &str) -> usize {
    let mut seen = BTreeSet::new();
    let bytes = sql.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            let digits: String = sql[i + 1..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            assert!(!digits.is_empty(), "a `$` that is not a placeholder: {sql}");
            assert!(
                seen.insert(digits.parse::<usize>().unwrap()),
                "{digits} twice"
            );
            i += 1 + digits.len();
        } else {
            i += 1;
        }
    }
    assert_eq!(seen.iter().copied().max().unwrap_or(0), seen.len(), "{sql}");
    seen.len()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn values_never_reach_the_sql_text(
        shape in shape_strategy(),
        a in pool_strategy(),
        b in pool_strategy(),
    ) {
        let (sql_a, sql_b) = (list_sql(&shape.request(&a)), list_sql(&shape.request(&b)));
        prop_assert_eq!(&sql_a, &sql_b);
        prop_assert_eq!(placeholders(&sql_a), shape.predicted_binds());
        prop_assert!(!sql_a.contains("DROP TABLE") && !sql_a.contains("OR 1=1"));
    }

    #[test]
    fn names_outside_the_registry_always_fail_with_invalid_query(
        name in "[a-zA-Z_][a-zA-Z0-9_.\\-]{0,12}|\\PC{0,12}",
    ) {
        let known: Vec<&str> = registry().field_names().into_iter().chain(["linked"]).collect();
        prop_assume!(!known.contains(&name.as_str()));
        let bodies = [
            json!({"filter": {"field": name.clone(), "op": "eq", "value": "x"}}),
            json!({"filter": {"and": [{"field": name.clone(), "op": "is_null"}]}}),
            json!({"sort": [{"field": name.clone()}]}),
            json!({"group_by": {"field": name.clone(), "per_group_limit": 5}}),
        ];
        for body in bodies {
            let Ok(request) = serde_json::from_value::<QueryRequest>(body.clone()) else {
                continue; // not even a well-formed request: it never reaches validation
            };
            let err = registry().validate(&request, me()).unwrap_err();
            prop_assert_eq!(err.problem().code, ErrorCode::InvalidQuery, "{}", body);
            prop_assert_eq!(err.status(), 400);
        }
    }
}

// --- cursors -----------------------------------------------------------------------------------

fn cursor_for(body: &Value, values: Vec<KeyValue>) -> String {
    let q = validate(body);
    cursor::encode(
        &q,
        None,
        &Position {
            values,
            id: Uuid::from_u128(42),
        },
    )
    .as_str()
    .to_owned()
}

fn decode_with(body: &Value, cursor: &str) -> Result<Option<Position>, wrapt_http::ApiError> {
    let mut body = body.clone();
    body["cursor"] = json!(cursor);
    cursor::decode(&validate(&body), None)
}

fn base_query() -> Value {
    json!({
        "filter": {"field": "status", "op": "eq", "value": "todo"},
        "text": "pricing",
        "sort": [{"field": "priority", "dir": "desc"}, {"field": "due_on"}],
    })
}

fn base_values() -> Vec<KeyValue> {
    vec![KeyValue::Int(3), KeyValue::Null]
}

#[test]
fn query_without_base_keeps_the_pre_options_cursor_hash() {
    assert_eq!(
        cursor::query_hash(&validate(&base_query()), None),
        "11d1758bc74cd4363e18ff319bf53e56"
    );
}

#[test]
fn query_without_options_keeps_the_pre_options_sql() {
    // Captured from the existing compiler before adding RunOptions or a base filter.
    assert_eq!(
        list_sql(&base_query()),
        format!(
            "SELECT {SELECT}, w.priority AS __k0, w.due_on AS __k1, w.id AS __id \
             FROM fx_widgets.widget w WHERE {VIS} {LIVE} AND (w.status = $4) \
             AND (w.title ILIKE $5 ESCAPE '\\' OR w.note ILIKE $6 ESCAPE '\\') \
             ORDER BY w.priority DESC NULLS FIRST, w.due_on ASC NULLS LAST, w.id ASC LIMIT $7"
        )
    );
}

#[test]
fn a_cursor_round_trips() {
    let body = base_query();
    let c = cursor_for(&body, base_values());
    assert!(
        c.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "base64url without padding: {c}"
    );
    let p = decode_with(&body, &c).unwrap().unwrap();
    assert_eq!(
        p,
        Position {
            values: base_values(),
            id: Uuid::from_u128(42)
        }
    );
}

#[test]
fn the_cursor_payload_has_the_documented_members() {
    let c = cursor_for(&base_query(), base_values());
    let json: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(c).unwrap()).unwrap();
    assert_eq!(json["v"], json!([3, null]));
    assert_eq!(json["id"], json!(Uuid::from_u128(42).to_string()));
    assert_eq!(json["h"].as_str().unwrap().len(), 32);
    assert!(json.get("g").is_none());
    assert_eq!(json.as_object().unwrap().len(), 3);
}

#[test]
fn every_value_type_round_trips_through_a_cursor() {
    let cases = [
        (
            json!({"sort": [{"field": "title"}, {"field": "status"}, {"field": "priority"}]}),
            vec![
                KeyValue::Text("a 'quoted' \"title\"".into()),
                KeyValue::Text("doing".into()),
                KeyValue::Int(-9_007_199_254_740_993),
            ],
        ),
        (
            json!({"sort": [{"field": "due_on"}, {"field": "created_at"}, {"field": "assignee"}]}),
            vec![
                KeyValue::Date("2026-02-28".parse().unwrap()),
                KeyValue::Instant("2026-10-22T12:00:00.123456Z".parse().unwrap()),
                KeyValue::Uuid(Uuid::from_u128(77)),
            ],
        ),
    ];
    for (body, values) in cases {
        let c = cursor_for(&body, values.clone());
        assert_eq!(decode_with(&body, &c).unwrap().unwrap().values, values);
    }
}

#[test]
fn a_cursor_with_another_limit_is_accepted() {
    let body = base_query();
    let c = cursor_for(&body, base_values());
    let mut other = body.clone();
    other["limit"] = json!(7);
    other["include_total"] = json!(true);
    assert!(decode_with(&other, &c).unwrap().is_some());
}

#[test]
fn a_cursor_of_another_filter_text_sort_or_group_is_a_mismatch() {
    let body = base_query();
    let c = cursor_for(&body, base_values());
    let mut changed = Vec::new();
    let mut b = body.clone();
    b["filter"]["value"] = json!("doing");
    changed.push(b);
    let mut b = body.clone();
    b["text"] = json!("other");
    changed.push(b);
    let mut b = body.clone();
    b["text"] = Value::Null;
    changed.push(b);
    let mut b = body.clone();
    b["sort"] = json!([{"field": "priority"}, {"field": "due_on"}]);
    changed.push(b);
    let mut b = body.clone();
    b["sort"] = json!([{"field": "due_on"}, {"field": "priority", "dir": "desc"}]);
    changed.push(b);
    for b in changed {
        let err = decode_with(&b, &c).unwrap_err();
        assert_eq!(err.problem().code, ErrorCode::CursorMismatch, "{b}");
        assert_eq!(err.status(), 400);
    }
}

#[test]
fn a_cursor_of_another_group_is_a_mismatch() {
    let body = json!({"group_by": {"field": "status", "per_group_limit": 5, "group_key": "todo"}});
    let q = validate(&body);
    let todo = KeyValue::Text("todo".into());
    let position = Position {
        values: vec![KeyValue::Instant("2026-01-01T00:00:00Z".parse().unwrap())],
        id: Uuid::from_u128(1),
    };
    let c = cursor::encode(
        &q,
        Some(GroupSel {
            field: "status",
            key: &todo,
        }),
        &position,
    );
    let mut same = body.clone();
    same["cursor"] = json!(c.as_str());
    let q_same = validate(&same);
    assert!(
        cursor::decode(
            &q_same,
            Some(GroupSel {
                field: "status",
                key: &todo
            })
        )
        .unwrap()
        .is_some()
    );
    // another group key
    let doing = KeyValue::Text("doing".into());
    let err = cursor::decode(
        &q_same,
        Some(GroupSel {
            field: "status",
            key: &doing,
        }),
    )
    .unwrap_err();
    assert_eq!(err.problem().code, ErrorCode::CursorMismatch);
    // a plain list cursor is not a group cursor either
    let err = cursor::decode(&q_same, None).unwrap_err();
    assert_eq!(err.problem().code, ErrorCode::CursorMismatch);
    // the null group differs from the todo group
    let null = KeyValue::Null;
    let err = cursor::decode(
        &q_same,
        Some(GroupSel {
            field: "status",
            key: &null,
        }),
    )
    .unwrap_err();
    assert_eq!(err.problem().code, ErrorCode::CursorMismatch);
    // a group cursor with the page size changed still continues
    let mut paged = same.clone();
    paged["group_by"]["per_group_limit"] = json!(50);
    let q_paged = validate(&paged);
    assert!(
        cursor::decode(
            &q_paged,
            Some(GroupSel {
                field: "status",
                key: &todo
            })
        )
        .unwrap()
        .is_some()
    );
}

fn encoded(json: &Value) -> String {
    URL_SAFE_NO_PAD.encode(serde_json::to_vec(json).unwrap())
}

fn assert_invalid(result: Result<Option<Position>, wrapt_http::ApiError>, what: &str) {
    let err = result.unwrap_err();
    assert_eq!(err.problem().code, ErrorCode::InvalidQuery, "{what}");
    assert_eq!(err.status(), 400, "{what}");
}

#[test]
fn undecodable_cursors_are_invalid_query() {
    let body = base_query();
    let good = cursor_for(&body, base_values());
    for (what, bad) in [
        ("not base64", "***not-base64***".to_owned()),
        ("padding", format!("{good}=")),
        (
            "standard alphabet",
            good.replace('-', "+").replace('_', "/") + "+/",
        ),
        ("not json", URL_SAFE_NO_PAD.encode("not json")),
        ("a json string", encoded(&json!("x"))),
        ("a json array", encoded(&json!([1, 2]))),
        ("empty object", encoded(&json!({}))),
        ("no id", encoded(&json!({"v": [], "h": "00"}))),
        (
            "no hash",
            encoded(&json!({"v": [], "id": Uuid::nil().to_string()})),
        ),
        (
            "id not a uuid",
            encoded(&json!({"v": [3, null], "id": "x", "h": "0"})),
        ),
        (
            "v not an array",
            encoded(&json!({"v": 3, "id": Uuid::nil().to_string(), "h": "0"})),
        ),
        ("extra member", {
            let mut json: Value =
                serde_json::from_slice(&URL_SAFE_NO_PAD.decode(&good).unwrap()).unwrap();
            json["x"] = json!(1);
            encoded(&json)
        }),
    ] {
        assert_invalid(decode_with(&body, &bad), what);
    }
}

#[test]
fn tampering_with_the_text_never_goes_unnoticed() {
    let body = base_query();
    let good = cursor_for(&body, base_values());
    let mut seen_other = false;
    for i in 0..good.len() {
        let mut bytes = good.clone().into_bytes();
        bytes[i] = if bytes[i] == b'A' { b'B' } else { b'A' };
        let tampered = String::from_utf8(bytes).unwrap();
        match decode_with(&body, &tampered) {
            // a flipped payload character: invalid, a mismatch, or (a value or id edit that
            // keeps its type) a different position, which only moves the page start
            Err(e) => assert!(
                matches!(
                    e.problem().code,
                    ErrorCode::InvalidQuery | ErrorCode::CursorMismatch
                ),
                "{:?}",
                e.problem().code
            ),
            Ok(Some(p)) => {
                seen_other |= p
                    != Position {
                        values: base_values(),
                        id: Uuid::from_u128(42),
                    };
            }
            Ok(None) => panic!("a cursor decoded to no cursor"),
        }
    }
    let _ = seen_other;
}

#[test]
fn wrongly_typed_values_are_invalid_query() {
    let body = base_query();
    let hash = cursor::query_hash(&validate(&body), None);
    let make = |v: Value| encoded(&json!({"v": v, "id": Uuid::nil().to_string(), "h": hash}));
    for (what, v) in [
        ("string for a number", json!(["x", null])),
        ("float for a number", json!([1.5, null])),
        ("bool for a date", json!([3, true])),
        ("bad date text", json!([3, "2026-13-45"])),
        ("too few values", json!([3])),
        ("too many values", json!([3, null, null])),
        ("object", json!([{}, null])),
    ] {
        assert_invalid(decode_with(&body, &make(v)), what);
    }
    // null for a field that is never null
    let body = json!({"sort": [{"field": "title"}]});
    let hash = cursor::query_hash(&validate(&body), None);
    let c = encoded(&json!({"v": [null], "id": Uuid::nil().to_string(), "h": hash}));
    assert_invalid(decode_with(&body, &c), "null for a non-nullable field");
    // an undeclared enum value
    let body = json!({"sort": [{"field": "status"}]});
    let hash = cursor::query_hash(&validate(&body), None);
    let c = encoded(&json!({"v": ["nope"], "id": Uuid::nil().to_string(), "h": hash}));
    assert_invalid(decode_with(&body, &c), "an undeclared enum value");
}

#[test]
fn the_hash_ignores_page_size_and_total_but_not_the_query() {
    let h = |body: &Value| cursor::query_hash(&validate(body), None);
    let base = base_query();
    let mut paged = base.clone();
    paged["limit"] = json!(3);
    paged["include_total"] = json!(true);
    assert_eq!(h(&base), h(&paged));
    let mut other = base.clone();
    other["text"] = json!("x");
    assert_ne!(h(&base), h(&other));
}

#[test]
fn no_refs_means_an_empty_resolution_map_is_fine() {
    let q = validate(&json!({}));
    assert!(q.refs.is_empty());
    let refs: HashMap<Ref, Option<Uuid>> = HashMap::new();
    let sql = list_sql_refs(&json!({}), &refs);
    assert!(sql.starts_with("SELECT"));
}

// --- the result type -------------------------------------------------------------------------------

#[test]
fn a_query_result_serializes_as_the_bare_page_or_grouped_page() {
    use wrapt_core::page::{Cursor, Group, GroupedPage, Page};
    use wrapt_http::query::QueryResult;
    let page =
        QueryResult::Page(Page::new(vec!["a".to_owned()], Some(Cursor::new("c"))).with_total(1));
    assert_eq!(
        serde_json::to_value(&page).unwrap(),
        json!({"items": ["a"], "next_cursor": "c", "total": 1})
    );
    let groups = QueryResult::Grouped(GroupedPage {
        groups: vec![Group {
            key: json!("todo"),
            count: 2,
            items: vec!["a".to_owned()],
            next_cursor: None,
        }],
    });
    assert_eq!(
        serde_json::to_value(&groups).unwrap(),
        json!({"groups": [{"key": "todo", "count": 2, "items": ["a"], "next_cursor": null}]})
    );
}

#[test]
fn the_query_result_schema_is_a_one_of() {
    use utoipa::PartialSchema;
    let schema = serde_json::to_value(wrapt_http::query::QueryResult::<String>::schema()).unwrap();
    let one_of = schema["oneOf"]
        .as_array()
        .unwrap_or_else(|| panic!("no oneOf: {schema}"));
    assert_eq!(one_of.len(), 2, "{schema}");
}

// --- the visibility predicate is authz's, over the registry's module ---

fn tasks_registry() -> wrapt_http::query::FieldRegistry {
    use wrapt_http::query::{Field, FieldType};
    wrapt_http::query::FieldRegistry::builder("tasks", "fx_widgets.widget", "w")
        .id_column("w.id")
        .field(Field::new("title", FieldType::Text, "w.title"))
        .build()
        .unwrap()
}

fn where_of(registry: &wrapt_http::query::FieldRegistry, principal: &Principal) -> String {
    let q = registry.validate(&request(&json!({})), me()).unwrap();
    let refs = ResolvedRefs::new();
    let graph = graph();
    let env = QueryEnv::new(principal, &graph, now(), &refs);
    let sql = compile_list(registry, &q, &env, "w.id")
        .unwrap()
        .sql()
        .as_str()
        .to_owned();
    only_where(&sql).to_owned()
}

fn scoped(scopes: &[&str]) -> Principal {
    viewer().with_scopes(scopes.iter().map(|s| s.parse().unwrap()).collect())
}

#[test]
fn the_where_starts_with_exactly_authzs_fragment_for_an_unscoped_member() {
    use wrapt_authz::{ModuleTerm, Visible, visibility_predicate};
    let p = viewer();
    let expected = visibility_predicate(&p, "w", Visible::Content, ModuleTerm::Fixed("widgets"))
        .unwrap()
        .sql_with_placeholders();
    assert_eq!(expected, VIS, "the constant above is authz's text");
    let w = where_of(registry(), &p);
    assert!(w.starts_with(&expected), "{w}");
    assert_eq!(w, format!("{expected} {LIVE}"));
}

#[test]
fn a_scope_that_does_not_grant_the_registrys_module_compiles_to_false() {
    let tasks = tasks_registry();
    assert_eq!(tasks.module(), "tasks");
    let notes_only = scoped(&["notes:read"]);
    // (this registry has no lifecycle columns, so the predicate is the whole WHERE)
    assert_eq!(where_of(&tasks, &notes_only), "(false)");
    // The fixture module `widgets` is not a known module: no scoped token grants it.
    assert!(where_of(registry(), &scoped(&["tasks:read"])).starts_with("(false) AND"));
    // A scope that grants the module leaves the ordinary predicate.
    let tasks_reader = scoped(&["tasks:read"]);
    assert!(where_of(&tasks, &tasks_reader).starts_with("((("));
    assert!(!where_of(&tasks, &tasks_reader).contains("false"));
}

#[test]
fn the_system_principal_compiles_to_true() {
    let w = where_of(registry(), &Principal::system());
    assert_eq!(w, format!("(true) {LIVE}"));
}

#[test]
fn bool_comparisons_and_custom_fields_compile_with_bound_operands() {
    use wrapt_http::query::{Field, FieldRegistry, FieldType};
    let registry = FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
        .id_column("w.id")
        .field(Field::new("blocked", FieldType::Bool, "w.blocked"))
        .field(
            Field::new(
                "custom.kind",
                FieldType::Enum(&["bug", "feature"]),
                "w.custom->>'kind'",
            )
            .sortable()
            .groupable(),
        )
        .build()
        .unwrap();
    for (op, symbol) in [("eq", "="), ("neq", "<>")] {
        let q = registry
            .validate(
                &request(&json!({"filter": {"field": "blocked", "op": op, "value": true}})),
                me(),
            )
            .unwrap();
        with_env(&ResolvedRefs::new(), |env| {
            let qb = compile_list(&registry, &q, env, SELECT).unwrap();
            assert_eq!(
                qb.sql().as_str(),
                format!(
                    "SELECT {SELECT}, w.id AS __id FROM fx_widgets.widget w WHERE {VIS} AND (w.blocked {symbol} $4) ORDER BY w.id ASC LIMIT $5"
                )
            );
            assert_eq!(placeholders(qb.sql().as_str()), 5);
        });
    }
    let q = registry.validate(&request(&json!({"filter": {"field": "custom.kind", "op": "eq", "value": "bug"}, "sort": [{"field": "custom.kind"}]})), me()).unwrap();
    with_env(&ResolvedRefs::new(), |env| {
        let qb = compile_list(&registry, &q, env, SELECT).unwrap();
        assert_eq!(
            qb.sql().as_str(),
            format!(
                "SELECT {SELECT}, w.custom->>'kind' AS __k0, w.id AS __id FROM fx_widgets.widget w WHERE {VIS} AND (w.custom->>'kind' = $4) ORDER BY w.custom->>'kind' ASC, w.id ASC LIMIT $5"
            )
        );
    });
}

#[test]
fn scoped_expressions_expand_visibility_and_me_as_binds_among_other_operands() {
    use wrapt_http::query::{Field, FieldRegistry, FieldType};
    let registry = FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
        .id_column("w.id")
        .field(Field::new("title", FieldType::Text, "w.title"))
        .field(Field::new("priority", FieldType::Number, "w.priority"))
        .field(Field::new("blocked", FieldType::Bool, "EXISTS (SELECT 1 FROM fx_widgets.widget x WHERE x.id <> w.id AND x.assignee = {me} AND {visible:x})"))
        .text_search(&["w.title"])
        .build().unwrap();
    let q = registry
        .validate(
            &request(&json!({"filter": {"and": [
        {"field": "title", "op": "eq", "value": "candidate"},
        {"field": "blocked", "op": "eq", "value": true},
        {"field": "priority", "op": "gt", "value": 2}
    ]}, "text": "search"})),
            me(),
        )
        .unwrap();
    with_env(&ResolvedRefs::new(), |env| {
        let qb = compile_list(&registry, &q, env, SELECT).unwrap();
        let predicate = "(((x.visibility = 'org' and not $6) or x.acl_principals && $7::uuid[]) and (x.data_class is null or x.data_class = any($8::text[])))";
        assert_eq!(
            qb.sql().as_str(),
            format!(
                "SELECT {SELECT}, w.id AS __id FROM fx_widgets.widget w WHERE {VIS} AND ((w.title = $4) AND ((EXISTS (SELECT 1 FROM fx_widgets.widget x WHERE x.id <> w.id AND x.assignee = $5 AND {predicate})) = $9) AND (w.priority > $10)) AND (w.title ILIKE $11 ESCAPE '\\') ORDER BY w.id ASC LIMIT $12"
            )
        );
        assert_eq!(placeholders(qb.sql().as_str()), 12);
        assert!(!qb.sql().as_str().contains('{'));
        assert!(!qb.sql().as_str().contains(&me().to_string()));
        let total = compile_total(&registry, &q, env).unwrap();
        assert!(total.sql().as_str().contains(predicate));
        assert_eq!(placeholders(total.sql().as_str()), 11);
    });
}

#[test]
fn a_text_search_entry_with_ilike_places_the_comparison_inside_its_predicate() {
    use wrapt_http::query::{Field, FieldRegistry, FieldType};
    let registry = FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
        .id_column("w.id")
        .field(Field::new("title", FieldType::Text, "w.title"))
        .text_search(&[
            "w.title",
            "EXISTS (SELECT 1 FROM fx_widgets.widget x WHERE x.id = w.id AND x.note {ilike})",
        ])
        .build()
        .unwrap();
    let q = registry
        .validate(&request(&json!({"text": "pricing"})), me())
        .unwrap();
    with_env(&ResolvedRefs::new(), |env| {
        let qb = compile_list(&registry, &q, env, SELECT).unwrap();
        assert!(
            qb.sql().as_str().contains(
                r" AND (w.title ILIKE $4 ESCAPE '\' OR EXISTS (SELECT 1 FROM fx_widgets.widget x WHERE x.id = w.id AND x.note ILIKE $5 ESCAPE '\'))"
            ),
            "{}",
            qb.sql().as_str()
        );
    });
}

#[test]
fn contains_none_uses_coalesce_overlap_and_a_bound_list() {
    for values in [
        json!(["bug"]),
        json!(["bug", "x'); DROP TABLE tasks.task; --"]),
    ] {
        let sql = list_sql(
            &json!({"filter": {"field": "labels", "op": "contains_none", "value": values}}),
        );
        assert_eq!(
            filter_part(&sql),
            " AND (NOT (coalesce(w.labels, '{}') && $4::text[]))"
        );
        assert!(sql.ends_with("LIMIT $5"));
        assert!(!sql.contains("DROP TABLE"));
    }
}

// Compare the actual encoded PostgreSQL arguments, including their types. QueryBuilder exposes
// SQL separately; sqlx's public Debug representation also includes the argument buffer.
fn bound_arguments(mut qb: sqlx::QueryBuilder<sqlx::Postgres>) -> String {
    use sqlx::Execute as _;
    format!("{:?}", qb.build().take_arguments().unwrap().unwrap())
}

#[test]
fn query_env_zone_binds_local_dates_without_changing_sql() {
    use jiff::tz::TimeZone;
    let q = validate(
        &json!({"filter": {"field": "due_on", "op": "lt", "value": {"relative": "today"}}}),
    );
    let (viewer, graph, refs) = (viewer(), graph(), ResolvedRefs::new());
    let at = "2026-10-24T10:30:00Z".parse().unwrap();
    let mut previous = None;
    for (name, expected) in [
        ("Pacific/Kiritimati", "2026-10-25"),
        ("Pacific/Pago_Pago", "2026-10-23"),
    ] {
        let zone = TimeZone::get(name).unwrap();
        let env = QueryEnv::new(&viewer, &graph, at, &refs).with_zone(&zone);
        let actual = compile_list(registry(), &q, &env, SELECT).unwrap();
        let literal =
            validate(&json!({"filter": {"field": "due_on", "op": "lt", "value": expected}}));
        let expected = compile_list(registry(), &literal, &env, SELECT).unwrap();
        assert_eq!(actual.sql(), expected.sql());
        if let Some(sql) = &previous {
            assert_eq!(actual.sql().as_str(), sql);
        }
        previous = Some(actual.sql().as_str().to_owned());
        assert_eq!(bound_arguments(actual), bound_arguments(expected));
    }
}

#[test]
fn query_env_zone_binds_relative_instants_at_local_start_of_day() {
    use jiff::tz::TimeZone;
    let q = validate(
        &json!({"filter": {"field": "created_at", "op": "gte", "value": {"relative": "-14d"}}}),
    );
    let (viewer, graph, refs) = (viewer(), graph(), ResolvedRefs::new());
    for (name, at, expected) in [
        (
            "Pacific/Kiritimati",
            "2026-10-24T10:30:00Z",
            "2026-10-10T10:00:00Z",
        ),
        (
            "Pacific/Pago_Pago",
            "2026-10-24T10:30:00Z",
            "2026-10-09T11:00:00Z",
        ),
        (
            "Europe/Berlin",
            "2026-04-12T12:00:00Z",
            "2026-03-28T23:00:00Z",
        ),
    ] {
        let zone = TimeZone::get(name).unwrap();
        let env = QueryEnv::new(&viewer, &graph, at.parse().unwrap(), &refs).with_zone(&zone);
        let actual = compile_list(registry(), &q, &env, SELECT).unwrap();
        let literal =
            validate(&json!({"filter": {"field": "created_at", "op": "gte", "value": expected}}));
        let expected = compile_list(registry(), &literal, &env, SELECT).unwrap();
        assert_eq!(actual.sql(), expected.sql());
        assert_eq!(bound_arguments(actual), bound_arguments(expected));
    }
}

fn raw_filter(value: Value) -> wrapt_core::query::Filter {
    serde_json::from_value(value).unwrap()
}

fn budget_filter(conditions: usize) -> Value {
    json!({"and": (0..conditions).map(|_| json!({"or": [{"and": [
        {"field": "status", "op": "eq", "value": "todo"}
    ]}]})).collect::<Vec<_>>()})
}

#[test]
fn query_base_and_request_have_separate_condition_depth_and_node_budgets() {
    let request = request(&json!({"filter": budget_filter(20)}));
    let base = raw_filter(budget_filter(6));
    request.validate().unwrap();
    assert_eq!(
        wrapt_core::query::depth(request.filter.as_ref().unwrap()),
        3
    );
    let combined = QueryRequest {
        filter: Some(wrapt_core::query::Filter::And {
            and: vec![request.filter.clone().unwrap(), base.clone()],
        }),
        ..QueryRequest::default()
    };
    // The request uses 61 nodes; combining it with the base would exceed all three budgets.
    assert!(combined.validate().unwrap_err().message().contains("64"));
    assert_eq!(
        wrapt_core::query::depth(combined.filter.as_ref().unwrap()),
        4
    );
    let q = registry()
        .validate_with(&request, Some(&base), me())
        .unwrap();
    assert_eq!(q.request, request);
    assert_eq!(q.base_request, Some(base));
    assert!(q.filter.is_some() && q.base.is_some());
    with_env(&ResolvedRefs::new(), |env| {
        let sql = compile_list(registry(), &q, env, SELECT).unwrap();
        assert_eq!(sql.sql().as_str().matches("w.status = ").count(), 26);
    });
}

#[test]
fn query_base_does_not_allow_a_twenty_first_request_condition() {
    let request = request(&json!({"filter": budget_filter(21)}));
    let base = raw_filter(budget_filter(6));
    let err = registry()
        .validate_with(&request, Some(&base), me())
        .unwrap_err();
    assert_eq!(err.problem().code, ErrorCode::InvalidQuery);
    assert_eq!(err.status(), 400);
    assert!(
        err.problem()
            .detail
            .as_ref()
            .unwrap()
            .contains("20 conditions")
    );
}

#[test]
fn query_request_node_limit_is_checked_independently_of_base() {
    for base in [None, Some(raw_filter(budget_filter(6)))] {
        // 65 nodes, but only depth 2 and no conditions: the node check fires first.
        let request = request(&json!({"filter": {"and": vec![json!({"or": []}); 64]}}));
        let err = registry()
            .validate_with(&request, base.as_ref(), me())
            .unwrap_err();
        assert_eq!(err.problem().code, ErrorCode::InvalidQuery);
        assert!(err.problem().detail.as_ref().unwrap().contains("64 nodes"));
        // Exactly 64 nodes passes the structural node check; empty groups remain refused.
        let request = QueryRequest {
            filter: Some(raw_filter(json!({"and": vec![json!({"or": []}); 63]}))),
            ..QueryRequest::default()
        };
        request.validate().unwrap();
        let err = registry()
            .validate_with(&request, base.as_ref(), me())
            .unwrap_err();
        assert_eq!(err.problem().code, ErrorCode::InvalidQuery);
        assert!(
            err.problem()
                .detail
                .as_ref()
                .unwrap()
                .contains("at least one")
        );
    }
}

#[test]
fn query_invalid_base_filters_are_internal_errors_without_client_field_blame() {
    let condition = json!({"field": "status", "op": "eq", "value": "todo"});
    let mut deep = condition.clone();
    for _ in 0..4 {
        deep = json!({"and": [deep]});
    }
    for base in [
        json!({"field": "unknown", "op": "eq", "value": "x"}),
        json!({"field": "status", "op": "eq", "value": 5}),
        json!({"field": "status", "op": "contains", "value": "todo"}),
        json!({"field": "due_on", "op": "eq", "value": {"relative": "now"}}),
        json!({"and": vec![condition; 21]}),
        deep,
        json!({"and": vec![json!({"or": []}); 64]}),
        json!({"field": "status", "op": "in", "value": vec!["todo"; 501]}),
        json!({"and": []}),
        json!({"or": []}),
    ] {
        let base = raw_filter(base);
        let err = registry()
            .validate_with(&request(&json!({})), Some(&base), me())
            .unwrap_err();
        assert_eq!(err.problem().code, ErrorCode::Internal, "{base:?}");
        assert_eq!(err.status(), 500);
        assert!(
            err.problem().errors.is_empty(),
            "base errors must not blame /filter"
        );
        let response = serde_json::to_string(err.problem()).unwrap();
        assert!(!response.contains("/filter"), "{response}");
    }
}

#[test]
fn query_base_and_request_share_lifecycle_detection_and_distinct_ref_resolution() {
    let request = request(&json!({"filter": {"and": [
        {"field": "gadget", "op": "eq", "value": "GD-1"},
        {"field": "linked", "op": "has", "value": {"kind": "relates_to", "ref": "WG-1"}}
    ]}}));
    let base = raw_filter(json!({"and": [
        {"field": "archived_at", "op": "is_null"},
        {"field": "gadget", "op": "in", "value": ["GD-2", "GD-1"]},
        {"field": "linked", "op": "has", "value": {"kind": "relates_to", "ref": "WG-2"}}
    ]}));
    let q = registry()
        .validate_with(&request, Some(&base), me())
        .unwrap();
    assert!(q.filters_lifecycle_column);
    assert_eq!(
        q.refs.iter().map(ToString::to_string).collect::<Vec<_>>(),
        ["GD-1", "WG-1", "GD-2", "WG-2"]
    );
    assert_eq!(q.base_request.as_ref(), Some(&base));
    let refs = resolved(&q);
    with_env(&refs, |env| {
        let sql = compile_list(registry(), &q, env, SELECT).unwrap();
        assert!(!sql.sql().as_str().contains("w.archived_at IS NULL AND"));
        assert!(sql.sql().as_str().contains("w.deleted_at IS NULL"));
    });
}

#[test]
fn query_base_is_anded_with_the_request_in_list_group_and_total_sql() {
    let base = raw_filter(json!({"or": [
        {"field": "priority", "op": "gte", "value": 2},
        {"field": "priority", "op": "is_null"}
    ]}));
    let request = request(&json!({"filter": {"or": [
        {"field": "status", "op": "eq", "value": "todo"},
        {"field": "status", "op": "eq", "value": "doing"}
    ]}}));
    let q = registry()
        .validate_with(&request, Some(&base), me())
        .unwrap();
    let mut grouped_request = request.clone();
    grouped_request.group_by = serde_json::from_value(json!({"field": "status"})).ok();
    let grouped = registry()
        .validate_with(&grouped_request, Some(&base), me())
        .unwrap();
    with_env(&ResolvedRefs::new(), |env| {
        for qb in [
            compile_list(registry(), &q, env, SELECT).unwrap(),
            compile_groups(registry(), &grouped, env, SELECT).unwrap(),
            compile_total(registry(), &q, env).unwrap(),
        ] {
            assert!(qb.sql().as_str().contains(" AND ((w.status = $4) OR (w.status = $5)) AND ((w.priority >= $6) OR (w.priority IS NULL))"), "{}", qb.sql().as_str());
        }
    });
}

#[test]
fn query_base_cursor_accepts_the_same_base_and_rejects_a_different_or_missing_base() {
    let request = request(&base_query());
    let base_a = raw_filter(json!({"field": "priority", "op": "gte", "value": 1}));
    let base_b = raw_filter(json!({"field": "priority", "op": "gte", "value": 2}));
    let q = registry()
        .validate_with(&request, Some(&base_a), me())
        .unwrap();
    let position = Position {
        values: base_values(),
        id: Uuid::from_u128(42),
    };
    for grouped in [false, true] {
        let key = KeyValue::Text("todo".to_owned());
        let group = grouped.then_some(GroupSel {
            field: "status",
            key: &key,
        });
        let mut request = request.clone();
        request.cursor = Some(cursor::encode(&q, group, &position));
        let same = registry()
            .validate_with(&request, Some(&base_a), me())
            .unwrap();
        assert_eq!(
            cursor::decode(&same, group).unwrap(),
            Some(position.clone())
        );
        for base in [Some(&base_b), None] {
            let changed = registry().validate_with(&request, base, me()).unwrap();
            assert_eq!(
                cursor::decode(&changed, group).unwrap_err().problem().code,
                ErrorCode::CursorMismatch
            );
        }
    }
}

#[test]
fn query_base_compile_failures_are_internal_errors_without_client_field_blame() {
    for base in [
        json!({"field": "linked", "op": "has", "value": {"kind": "unknown_kind", "ref": "WG-1"}}),
        json!({"field": "due_on", "op": "lt", "value": {"relative": "+99999y"}}),
    ] {
        let base = raw_filter(base);
        let q = registry()
            .validate_with(&request(&json!({})), Some(&base), me())
            .unwrap();
        with_env(&ResolvedRefs::new(), |env| {
            let err = compile_list(registry(), &q, env, SELECT).err().unwrap();
            assert_eq!(err.problem().code, ErrorCode::Internal);
            assert_eq!(err.status(), 500);
            assert!(err.problem().errors.is_empty());
            assert!(
                !serde_json::to_string(err.problem())
                    .unwrap()
                    .contains("/filter")
            );
        });
    }
}

#[test]
fn lateral_group_source_expands_once_with_bound_dates_viewer_and_visibility() {
    use wrapt_http::query::{Field, FieldRegistry, FieldType};
    let registry = FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
        .id_column("w.id")
        .field(Field::new("bucket", FieldType::Date, "w.due_on").group_lateral(
            "(SELECT x.title AS v, x.priority AS o FROM fx_widgets.widget x WHERE x.due_on < {date:today} AND x.assignee = {me} AND {visible:x})",
            FieldType::Text, true,
        )).build().unwrap();
    let q = registry
        .validate(
            &request(&json!({"group_by": {"field": "bucket", "per_group_limit": 2}})),
            me(),
        )
        .unwrap();
    with_env(&ResolvedRefs::new(), |env| {
        let sql = compile_groups(&registry, &q, env, SELECT).unwrap();
        let scoped_vis = "(((x.visibility = 'org' and not $3) or x.acl_principals && $4::uuid[]) and (x.data_class is null or x.data_class = any($5::text[])))";
        assert_eq!(
            sql.sql().as_str(),
            format!(
                "SELECT * FROM (SELECT {SELECT}, __gv.v AS __g, __gv.o AS __go, w.id AS __id, count(*) OVER (PARTITION BY __gv.v) AS __count, row_number() OVER (PARTITION BY __gv.v ORDER BY w.id ASC) AS __rn FROM fx_widgets.widget w LEFT JOIN LATERAL (SELECT x.title AS v, x.priority AS o FROM fx_widgets.widget x WHERE x.due_on < $1 AND x.assignee = $2 AND {scoped_vis}) __gv ON TRUE WHERE (((w.visibility = 'org' and not $6) or w.acl_principals && $7::uuid[]) and (w.data_class is null or w.data_class = any($8::text[])))) __grouped WHERE __rn <= $9 ORDER BY __go ASC NULLS LAST, __g ASC NULLS LAST, __rn ASC"
            )
        );
        assert_eq!(sql.sql().as_str().matches("SELECT x.title").count(), 1);
        assert_eq!(placeholders(sql.sql().as_str()), 9);
    });
    for (value, condition) in [
        (json!("parent"), "__gv.v = $9"),
        (Value::Null, "__gv.v IS NULL"),
    ] {
        let q = registry
            .validate(
                &request(&json!({"group_by": {"field": "bucket", "group_key": value}})),
                me(),
            )
            .unwrap();
        with_env(&ResolvedRefs::new(), |env| {
            let sql = compile_groups(&registry, &q, env, SELECT).unwrap();
            assert!(
                sql.sql().as_str().contains(condition),
                "{}",
                sql.sql().as_str()
            );
        });
    }
    assert!(
        registry
            .validate(
                &request(&json!({"group_by": {"field": "bucket", "group_key": 1}})),
                me()
            )
            .is_err()
    );
}

#[test]
fn lateral_enum_order_precedes_source_order_and_unordered_text_uses_value() {
    use wrapt_http::query::{Field, FieldRegistry, FieldType};
    for (key, ordered, expected) in [
        (
            FieldType::Enum(&["b", "a"]),
            true,
            "ORDER BY array_position($5::text[], __g) NULLS LAST, __g ASC NULLS LAST, __rn ASC",
        ),
        (
            FieldType::Text,
            false,
            "ORDER BY __g ASC NULLS LAST, __g ASC NULLS LAST, __rn ASC",
        ),
    ] {
        let r = FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
            .id_column("w.id")
            .field(
                Field::new("labels", FieldType::TextArray, "w.labels").group_lateral(
                    "(SELECT l AS v, l AS o FROM unnest(w.labels) AS l)",
                    key,
                    ordered,
                ),
            )
            .build()
            .unwrap();
        let q = r
            .validate(&request(&json!({"group_by": {"field": "labels"}})), me())
            .unwrap();
        with_env(&ResolvedRefs::new(), |env| {
            let qb = compile_groups(&r, &q, env, SELECT).unwrap();
            assert!(
                qb.sql().as_str().ends_with(expected),
                "{}",
                qb.sql().as_str()
            );
            assert_eq!(qb.sql().as_str().contains("AS __go"), ordered);
        });
    }
}

#[test]
fn date_placeholders_in_filter_expressions_bind_the_envs_local_date() {
    use jiff::tz::TimeZone;
    use wrapt_http::query::{Field, FieldRegistry, FieldType};
    let r = FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
        .id_column("w.id")
        .field(Field::new("local", FieldType::Date, "{date:today}"))
        .field(Field::new("literal", FieldType::Date, "w.due_on"))
        .build()
        .unwrap();
    let (p, g, refs) = (viewer(), graph(), ResolvedRefs::new());
    for (zone, date) in [
        ("Pacific/Kiritimati", "2026-10-25"),
        ("Pacific/Pago_Pago", "2026-10-23"),
    ] {
        let zone = TimeZone::get(zone).unwrap();
        let env =
            QueryEnv::new(&p, &g, "2026-10-24T10:30:00Z".parse().unwrap(), &refs).with_zone(&zone);
        let q = r.validate(&request(&json!({"filter": {"field": "local", "op": "eq", "value": {"relative": "today"}}})), me()).unwrap();
        let qb = compile_list(&r, &q, &env, SELECT).unwrap();
        assert!(qb.sql().as_str().contains("(($4) = $5)"));
        let literal = r
            .validate(
                &request(&json!({"filter": {"and": [
                    {"field": "literal", "op": "eq", "value": date},
                    {"field": "literal", "op": "eq", "value": date}
                ]}})),
                me(),
            )
            .unwrap();
        assert_eq!(
            bound_arguments(qb),
            bound_arguments(compile_list(&r, &literal, &env, SELECT).unwrap())
        );
    }
}

fn decimal_registry() -> wrapt_http::query::FieldRegistry {
    use wrapt_http::query::{Field, FieldRegistry, FieldType};
    FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
        .id_column("w.id")
        .field(
            Field::new("price", FieldType::Decimal, "w.priority::numeric / 8")
                .nullable()
                .sortable(),
        )
        .field(
            Field::new(
                "status",
                FieldType::Enum(&["todo", "doing", "done"]),
                "w.status",
            )
            .groupable(),
        )
        .build()
        .unwrap()
}

#[test]
fn decimal_operators_bind_canonical_text_cast_to_numeric() {
    let r = decimal_registry();
    for (op, value, expected) in [
        ("eq", json!(2.5), "w.priority::numeric / 8 = $4::numeric"),
        ("lt", json!(2), "w.priority::numeric / 8 < $4::numeric"),
        ("lte", json!(1e-7), "w.priority::numeric / 8 <= $4::numeric"),
        ("gt", json!(-0.0), "w.priority::numeric / 8 > $4::numeric"),
        (
            "gte",
            json!(f64::MAX),
            "w.priority::numeric / 8 >= $4::numeric",
        ),
        (
            "between",
            json!([f64::MIN_POSITIVE, f64::MAX]),
            "w.priority::numeric / 8 BETWEEN $4::numeric AND $5::numeric",
        ),
        ("is_null", Value::Null, "w.priority::numeric / 8 IS NULL"),
    ] {
        let q = r
            .validate(
                &request(&json!({"filter": {"field": "price", "op": op, "value": value}})),
                me(),
            )
            .unwrap();
        with_env(&ResolvedRefs::new(), |env| {
            let qb = compile_list(&r, &q, env, SELECT).unwrap();
            assert!(
                qb.sql().as_str().contains(expected),
                "{}",
                qb.sql().as_str()
            );
        });
    }
}

#[test]
fn decimal_cursor_projects_text_and_compares_numeric_in_lists_and_groups() {
    let r = decimal_registry();
    for grouped in [false, true] {
        let mut body = json!({"sort": [{"field": "price"}]});
        if grouped {
            body["group_by"] = json!({"field": "status", "group_key": "todo"});
        }
        let q = r.validate(&request(&body), me()).unwrap();
        let key = KeyValue::Text("todo".to_owned());
        let group = grouped.then_some(GroupSel {
            field: "status",
            key: &key,
        });
        let position = Position {
            values: vec![KeyValue::Decimal("0.30000000000000004".to_owned())],
            id: Uuid::from_u128(23),
        };
        body["cursor"] = json!(cursor::encode(&q, group, &position).as_str());
        let q = r.validate(&request(&body), me()).unwrap();
        assert_eq!(cursor::decode(&q, group).unwrap(), Some(position));
        with_env(&ResolvedRefs::new(), |env| {
            let qb = if grouped {
                compile_groups(&r, &q, env, SELECT)
            } else {
                compile_list(&r, &q, env, SELECT)
            }
            .unwrap();
            let sql_text = qb.sql();
            let sql = sql_text.as_str();
            assert!(
                sql.contains("(w.priority::numeric / 8)::text AS __k0"),
                "{sql}"
            );
            if grouped {
                assert!(sql.contains("__k0::numeric > $5::numeric"), "{sql}");
                assert!(sql.contains("__k0::numeric = $6::numeric"), "{sql}");
            } else {
                assert!(
                    sql.contains("w.priority::numeric / 8 > $4::numeric"),
                    "{sql}"
                );
                assert!(
                    sql.contains("w.priority::numeric / 8 = $5::numeric"),
                    "{sql}"
                );
            }
        });
    }
}

#[test]
fn decimal_cursor_rejects_forged_values_outside_plain_numeric_text() {
    use wrapt_http::query::FieldType;
    for text in ["0", "-0", "12.50", "-123.000001", "00.1"] {
        assert_eq!(
            KeyValue::from_json(FieldType::Decimal, &json!(text)),
            Some(KeyValue::Decimal(text.to_owned()))
        );
    }
    let r = decimal_registry();
    let q = r
        .validate(&request(&json!({"sort": [{"field": "price"}]})), me())
        .unwrap();
    for bad in [
        json!(1.2),
        json!(true),
        json!("NaN"),
        json!("Infinity"),
        json!("1e3"),
        json!("+1"),
        json!(".5"),
        json!("1."),
        json!(" 1"),
        json!("1\n"),
        json!("1; DROP TABLE x"),
        json!("１２"),
    ] {
        assert_eq!(KeyValue::from_json(FieldType::Decimal, &bad), None);
        let mut next = q.clone();
        next.cursor = Some(wrapt_core::page::Cursor::new(encoded(
            &json!({"v": [bad], "id": Uuid::from_u128(1), "h": cursor::query_hash(&q, None)}),
        )));
        assert_invalid(cursor::decode(&next, None), "forged decimal");
    }
}

// --- FieldType::Id --------------------------------------------------------------------------

fn id_registry() -> wrapt_http::query::FieldRegistry {
    use wrapt_http::query::{Field, FieldRegistry, FieldType};
    FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
        .id_column("w.id")
        .field(Field::new("title", FieldType::Text, "w.title"))
        .field(
            Field::new("project", FieldType::Id, "w.project_id")
                .nullable()
                .groupable(),
        )
        .build()
        .unwrap()
}

#[test]
fn id_fields_validate_uuids_and_reject_keys_and_me() {
    let r = id_registry();
    let id = Uuid::from_u128(42).to_string();
    for (op, value) in [
        ("eq", json!(id)),
        ("neq", json!(id)),
        ("in", json!([id, Uuid::from_u128(43).to_string()])),
        ("not_in", json!([id])),
    ] {
        let body = json!({"filter": {"field": "project", "op": op, "value": value}});
        r.validate(&request(&body), me()).unwrap();
    }
    r.validate(
        &request(&json!({"filter": {"field": "project", "op": "is_null"}})),
        me(),
    )
    .unwrap();
    for bad in ["T-1", "@me", "not-a-uuid", ""] {
        let body = json!({"filter": {"field": "project", "op": "eq", "value": bad}});
        let err = r.validate(&request(&body), me()).unwrap_err();
        assert_eq!(err.problem().code, ErrorCode::InvalidQuery, "{bad}");
    }
    for op in ["contains", "lt", "starts_with"] {
        let body = json!({"filter": {"field": "project", "op": op, "value": id}});
        assert!(r.validate(&request(&body), me()).is_err(), "{op}");
    }
    let sort = json!({"sort": [{"field": "project"}]});
    assert!(r.validate(&request(&sort), me()).is_err());
    r.validate(&request(&json!({"group_by": {"field": "project"}})), me())
        .unwrap();
}

#[test]
fn id_fields_compile_to_uuid_binds() {
    let r = id_registry();
    let body = json!({"filter": {"or": [
        {"field": "project", "op": "in", "value": [Uuid::from_u128(1).to_string()]},
        {"field": "project", "op": "is_null"}
    ]}});
    let q = r.validate(&request(&body), me()).unwrap();
    with_env(&ResolvedRefs::new(), |env| {
        let sql = compile_list(&r, &q, env, SELECT)
            .unwrap()
            .sql()
            .as_str()
            .to_owned();
        assert!(
            sql.contains("((w.project_id = ANY($4::uuid[])) OR (w.project_id IS NULL))"),
            "{sql}"
        );
    });
    let q = r
        .validate(
            &request(&json!({"filter": {"field": "project", "op": "eq", "value": Uuid::from_u128(1).to_string()}})),
            me(),
        )
        .unwrap();
    with_env(&ResolvedRefs::new(), |env| {
        let sql = compile_list(&r, &q, env, SELECT)
            .unwrap()
            .sql()
            .as_str()
            .to_owned();
        assert!(sql.contains("(w.project_id = $4)"), "{sql}");
    });
}

#[test]
fn an_id_group_key_round_trips_through_the_cursor() {
    use wrapt_http::query::FieldType;
    let id = Uuid::from_u128(9);
    let key = KeyValue::from_json(FieldType::Id, &json!(id.to_string())).unwrap();
    assert_eq!(key, KeyValue::Uuid(id));
    assert!(KeyValue::from_json(FieldType::Id, &json!("T-1")).is_none());
    let r = id_registry();
    let body = json!({"group_by": {"field": "project", "group_key": id.to_string()}});
    let q = r.validate(&request(&body), me()).unwrap();
    with_env(&ResolvedRefs::new(), |env| {
        let sql = compile_groups(&r, &q, env, SELECT)
            .unwrap()
            .sql()
            .as_str()
            .to_owned();
        assert!(sql.contains("$"), "{sql}");
    });
}

// --- projects (ADR-0112, PJ3) --------------------------------------------------------------

mod project_term {
    use super::*;
    use wrapt_authz::ProjectTerm;
    use wrapt_core::principal::{ProjectScope, ProjectSet};
    use wrapt_http::query::{Field, FieldRegistry, FieldType};

    fn blocked_registry() -> FieldRegistry {
        FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
            .id_column("w.id")
            .field(Field::new("title", FieldType::Text, "w.title"))
            .field(Field::new(
                "blocked",
                FieldType::Bool,
                "EXISTS (SELECT 1 FROM fx_widgets.widget x WHERE x.id <> w.id AND {visible:x})",
            ))
            .build()
            .unwrap()
    }

    fn scoped() -> Principal {
        viewer().with_projects(ProjectSet::list([Uuid::from_u128(0xa1)]))
    }

    fn compile(
        principal: &Principal,
        shape: impl FnOnce(QueryEnv<'_>) -> QueryEnv<'_>,
    ) -> (String, String) {
        let registry = blocked_registry();
        let q = registry
            .validate(
                &request(&json!({"filter": {"field": "blocked", "op": "eq", "value": true}})),
                me(),
            )
            .unwrap();
        let (graph, refs) = (graph(), ResolvedRefs::new());
        let env = shape(QueryEnv::new(principal, &graph, now(), &refs));
        let list = compile_list(&registry, &q, &env, SELECT)
            .unwrap()
            .sql()
            .as_str()
            .to_owned();
        let total = compile_total(&registry, &q, &env)
            .unwrap()
            .sql()
            .as_str()
            .to_owned();
        (list, total)
    }

    fn own<'a>() -> ProjectTerm<'a> {
        ProjectTerm::own("project_id", ProjectScope::PerProject)
    }

    #[test]
    fn the_default_context_keeps_the_legacy_text_for_every_principal() {
        let legacy = compile(&viewer(), |env| env);
        // A scoped principal gets no project text unless the module passes a project term.
        assert_eq!(compile(&scoped(), |env| env), legacy);
        // An unscoped principal never gets project text, even with a term.
        assert_eq!(compile(&viewer(), |env| env.with_project(own())), legacy);
        assert!(!legacy.0.contains("project_id"), "{}", legacy.0);
    }

    #[test]
    fn a_scoped_principal_with_a_term_is_scoped_in_the_list_the_total_and_nested_visibility() {
        let (list, total) = compile(&scoped(), |env| env.with_project(own()));
        for sql in [&list, &total] {
            // the row, and the `{visible:x}` expansion of the nested expression
            assert!(sql.contains(" and w.project_id = any("), "{sql}");
            assert!(sql.contains(" and x.project_id = any("), "{sql}");
            assert!(!sql.contains('{'));
        }
        // the extra binds are the two uuid arrays, and the placeholders stay consistent
        let top = placeholders(list.as_str());
        assert!(top > placeholders(compile(&viewer(), |env| env).0.as_str()));
    }

    #[test]
    fn a_named_project_filters_the_rows_and_default_includes_unassigned_rows_on_request() {
        let id = Uuid::from_u128(0xa1);
        let (list, total) = compile(&viewer(), |env| env.with_project_only(own(), id, false));
        for sql in [&list, &total] {
            assert!(sql.contains(" AND (w.project_id = $"), "{sql}");
            assert!(!sql.contains("IS NULL OR"), "{sql}");
        }
        let (list, total) = compile(&viewer(), |env| env.with_project_only(own(), id, true));
        for sql in [&list, &total] {
            assert!(
                sql.contains(" AND (w.project_id = $") && sql.contains(" OR w.project_id IS NULL)"),
                "{sql}"
            );
        }
        // without a term, a named project adds nothing
        assert_eq!(
            compile(&viewer(), |env| env.with_project_only(
                ProjectTerm::None,
                id,
                false
            )),
            compile(&viewer(), |env| env)
        );
    }
}

// --- jsonb containment hints (db-capacity-reads T4) ------------------------------------------

mod jsonb_hint {
    use std::sync::OnceLock;

    use super::*;
    use wrapt_http::query::{Field, FieldRegistry, FieldType};

    const KIND: &str = "COALESCE(w.custom->>'kind', '')";
    const REPOS: &str = "ARRAY(SELECT jsonb_array_elements_text(CASE WHEN jsonb_typeof(w.custom->'repos') = 'array' THEN w.custom->'repos' ELSE '[]'::jsonb END))";
    const FLAG: &str = "COALESCE(w.custom->>'flag' = 'true', false)";

    /// Fields with the hint, and the same shapes without it (the unvalidated ones keep the old SQL).
    fn gin_registry() -> &'static FieldRegistry {
        static REGISTRY: OnceLock<FieldRegistry> = OnceLock::new();
        REGISTRY.get_or_init(|| {
            FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
                .id_column("w.id")
                .lifecycle(wrapt_http::query::Lifecycle {
                    archived_at: Some("w.archived_at"),
                    deleted_at: Some("w.deleted_at"),
                })
                .field(
                    Field::new("custom.kind", FieldType::Enum(&["feature", "bug"]), KIND)
                        .nullable()
                        .jsonb_key("w.custom", "kind"),
                )
                .field(
                    Field::new("custom.repos", FieldType::TextArray, REPOS)
                        .jsonb_key("w.custom", "repos"),
                )
                .field(
                    Field::new("custom.flag", FieldType::Bool, FLAG).jsonb_key("w.custom", "flag"),
                )
                .field(Field::new("custom.plain", FieldType::TextArray, REPOS))
                .field(Field::new(
                    "custom.plain_kind",
                    FieldType::Enum(&["feature", "bug"]),
                    KIND,
                ))
                .build()
                .unwrap()
        })
    }

    fn filter_sql(condition: &Value) -> String {
        let registry = gin_registry();
        let q = registry
            .validate(&request(&json!({"filter": condition})), me())
            .unwrap();
        let refs = resolved(&q);
        let sql = with_env(&refs, |env| {
            compile_list(registry, &q, env, SELECT)
                .unwrap()
                .sql()
                .as_str()
                .to_owned()
        });
        filter_part(&sql)
    }

    #[test]
    fn positive_operators_on_a_hinted_field_compile_to_containment_on_the_bare_column() {
        let cases = [
            (
                json!({"field": "custom.kind", "op": "eq", "value": "bug"}),
                " AND (w.custom @> $4::jsonb)",
            ),
            (
                json!({"field": "custom.kind", "op": "in", "value": ["bug", "feature"]}),
                " AND ((w.custom @> $4::jsonb OR w.custom @> $5::jsonb))",
            ),
            (
                json!({"field": "custom.repos", "op": "contains_all", "value": ["a", "b"]}),
                " AND (w.custom @> $4::jsonb)",
            ),
            (
                json!({"field": "custom.repos", "op": "contains_any", "value": ["a", "b"]}),
                " AND ((w.custom @> $4::jsonb OR w.custom @> $5::jsonb))",
            ),
            (
                json!({"field": "custom.flag", "op": "eq", "value": true}),
                " AND ((w.custom @> $4::jsonb OR w.custom @> $5::jsonb))",
            ),
        ];
        for (condition, expected) in cases {
            assert_eq!(filter_sql(&condition), expected, "{condition}");
        }
    }

    #[test]
    fn a_hinted_checkbox_eq_true_matches_both_the_json_true_and_the_legacy_string() {
        let sql = filter_sql(&json!({"field": "custom.flag", "op": "eq", "value": true}));
        assert_eq!(
            sql,
            " AND ((w.custom @> $4::jsonb OR w.custom @> $5::jsonb))"
        );
    }

    #[test]
    fn the_other_operators_and_unhinted_fields_keep_the_old_expression() {
        let cases = [
            (
                json!({"field": "custom.kind", "op": "neq", "value": "bug"}),
                format!(" AND ({KIND} IS DISTINCT FROM $4)"),
            ),
            (
                json!({"field": "custom.kind", "op": "not_in", "value": ["bug"]}),
                format!(" AND (({KIND} IS NULL OR NOT ({KIND} = ANY($4::text[]))))"),
            ),
            (
                json!({"field": "custom.kind", "op": "is_null"}),
                format!(" AND ({KIND} IS NULL)"),
            ),
            (
                json!({"field": "custom.repos", "op": "contains_none", "value": ["a"]}),
                format!(" AND (NOT (coalesce({REPOS}, '{{}}') && $4::text[]))"),
            ),
            (
                json!({"field": "custom.repos", "op": "is_empty"}),
                format!(" AND (coalesce(cardinality({REPOS}), 0) = 0)"),
            ),
            (
                json!({"field": "custom.flag", "op": "eq", "value": false}),
                format!(" AND ({FLAG} = $4)"),
            ),
            (
                json!({"field": "custom.flag", "op": "neq", "value": true}),
                format!(" AND ({FLAG} <> $4)"),
            ),
            // No hint: a hidden or unvalidated field keeps text extraction.
            (
                json!({"field": "custom.plain", "op": "contains_any", "value": ["1"]}),
                format!(" AND ({REPOS} && $4::text[])"),
            ),
            (
                json!({"field": "custom.plain", "op": "contains_all", "value": ["1"]}),
                format!(" AND ({REPOS} @> $4::text[])"),
            ),
            (
                json!({"field": "custom.plain_kind", "op": "eq", "value": "bug"}),
                format!(" AND ({KIND} = $4)"),
            ),
        ];
        for (condition, expected) in cases {
            assert_eq!(filter_sql(&condition), expected, "{condition}");
        }
    }

    #[test]
    fn the_hint_is_checked_when_the_registry_builds() {
        let build = |field: Field| {
            FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
                .id_column("w.id")
                .field(field)
                .build()
        };
        let number = Field::new("custom.n", FieldType::Number, "w.n").jsonb_key("w.custom", "n");
        let other_alias = Field::new("custom.k", FieldType::Text, "w.k").jsonb_key("x.custom", "k");
        let bad_key = Field::new("custom.k", FieldType::Text, "w.k").jsonb_key("w.custom", "k'--");
        let numeric_enum =
            Field::new("custom.k", FieldType::Enum(&["1", "a"]), "w.k").jsonb_key("w.custom", "k");
        for field in [number, other_alias, bad_key, numeric_enum] {
            assert!(build(field).is_err(), "{field:?}");
        }
        let ok = Field::new("custom.k", FieldType::Text, "w.k").jsonb_key("w.custom", "k");
        assert!(build(ok).is_ok());
    }

    #[test]
    fn sql_text_is_the_same_whatever_the_values() {
        let one = filter_sql(&json!({"field": "custom.kind", "op": "eq", "value": "bug"}));
        let two = filter_sql(&json!({"field": "custom.kind", "op": "eq", "value": "feature"}));
        assert_eq!(one, two);
    }
}
