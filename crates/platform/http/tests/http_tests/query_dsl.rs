//! Validation of query requests against the widgets registry, and the text DSL
//! (ADR-0004 D14).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

use proptest::prelude::*;
use rstest::rstest;
use serde_json::{Value, json};
use wrapt_core::ErrorCode;
use wrapt_core::id::UserId;
use wrapt_core::query::{Filter, Op, QueryRequest};
use wrapt_http::query::dsl;
use wrapt_http::query::{FieldRegistry, Operand, Target, Typed, ValidFilter, ValidatedQuery};
use wrapt_http::{ApiError, ListQuery};

fn reg() -> &'static FieldRegistry {
    wrapt_fixture_widgets::http::fields()
}

fn me() -> UserId {
    UserId::from(uuid::Uuid::from_u128(0x00ab_cdef))
}

fn request(body: Value) -> QueryRequest {
    serde_json::from_value(body).unwrap()
}

fn validate(body: Value) -> Result<ValidatedQuery, ApiError> {
    reg().validate(&request(body), me())
}

fn ok(body: Value) -> ValidatedQuery {
    validate(body.clone()).unwrap_or_else(|e| panic!("{body} should validate: {:?}", e.problem()))
}

fn assert_invalid(err: &ApiError) {
    assert_eq!(
        err.problem().code,
        ErrorCode::InvalidQuery,
        "{:?}",
        err.problem()
    );
    assert_eq!(err.status(), 400);
}

fn invalid(body: Value, needle: &str) -> ApiError {
    let err = validate(body.clone())
        .err()
        .unwrap_or_else(|| panic!("{body} should be rejected"));
    assert_invalid(&err);
    let detail = err.problem().detail.clone().unwrap_or_default();
    assert!(
        detail.contains(needle),
        "detail {detail:?} should mention {needle:?} for {body}"
    );
    err
}

fn cond(field: &str, op: &str, value: &Value) -> Value {
    json!({"filter": {"field": field, "op": op, "value": value}})
}

// ---- the operator and type table ----------------------------------------------------------

const ALL_OPS: [Op; 17] = [
    Op::Eq,
    Op::Neq,
    Op::Lt,
    Op::Lte,
    Op::Gt,
    Op::Gte,
    Op::Between,
    Op::In,
    Op::NotIn,
    Op::Contains,
    Op::StartsWith,
    Op::ContainsAny,
    Op::ContainsAll,
    Op::ContainsNone,
    Op::IsNull,
    Op::IsEmpty,
    Op::Has,
];

fn op_name(op: Op) -> String {
    serde_json::to_value(op)
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

/// A valid value for `(field, op)` when the pair is in the D14 table.
#[allow(clippy::too_many_lines)]
fn sample(field: &str, op: Op) -> Option<Value> {
    use Op::*;
    let nullable = [
        "note",
        "priority",
        "due_on",
        "assignee",
        "gadget",
        "archived_at",
    ];
    if op == IsNull {
        return nullable.contains(&field).then_some(Value::Null);
    }
    let uuid = "00000000-0000-0000-0000-000000000042";
    match (field, op) {
        ("title" | "note", Eq | Neq | Contains | StartsWith) => Some(json!("x")),
        ("status", Eq | Neq) => Some(json!("todo")),
        ("status", In | NotIn) => Some(json!(["todo", "doing"])),
        ("priority", Eq | Lt | Lte | Gt | Gte) => Some(json!(3)),
        ("priority", Between) => Some(json!([1, 5])),
        ("due_on", Eq | Lt | Lte | Gt | Gte) => Some(json!("2026-11-05")),
        ("due_on", Between) => Some(json!(["2026-01-01", "2026-02-01"])),
        ("created_at" | "archived_at", Eq | Lt | Lte | Gt | Gte) => {
            Some(json!("2026-11-05T10:00:00Z"))
        }
        ("created_at" | "archived_at", Between) => {
            Some(json!(["2026-01-01T00:00:00Z", "2026-02-01T00:00:00Z"]))
        }
        ("assignee", Eq | Neq) => Some(json!("@me")),
        ("assignee", In | NotIn) => Some(json!(["@me", uuid])),
        ("gadget", Eq | Neq) => Some(json!("GD-1")),
        ("gadget", In | NotIn) => Some(json!(["GD-1", "gd-2"])),
        ("labels", ContainsAny | ContainsAll | ContainsNone) => Some(json!(["a"])),
        ("labels", IsEmpty) => Some(Value::Null),
        ("linked", Has) => Some(json!({"kind": "relates_to", "ref": "WG-1"})),
        _ => None,
    }
}

#[test]
fn every_operator_type_pair_of_the_table_is_accepted_and_every_other_rejected() {
    let mut accepted = 0;
    let fields = [
        "title",
        "note",
        "status",
        "priority",
        "due_on",
        "created_at",
        "archived_at",
        "assignee",
        "gadget",
        "labels",
        "linked",
    ];
    for field in fields {
        for op in ALL_OPS {
            let name = op_name(op);
            match sample(field, op) {
                Some(value) => {
                    let body = if value.is_null() {
                        json!({"filter": {"field": field, "op": name}})
                    } else {
                        cond(field, &name, &value)
                    };
                    ok(body);
                    accepted += 1;
                }
                None => {
                    // Rejected whatever the value is: try a few shapes.
                    for value in [json!("x"), json!(3), json!(["a", "b"]), Value::Null] {
                        let body = if value.is_null() {
                            json!({"filter": {"field": field, "op": name}})
                        } else {
                            cond(field, &name, &value)
                        };
                        let err = validate(body.clone())
                            .err()
                            .unwrap_or_else(|| panic!("{field} {name} should be rejected: {body}"));
                        assert_invalid(&err);
                    }
                }
            }
        }
    }
    assert!(accepted > 50, "{accepted}");
}

#[test]
fn is_null_needs_a_nullable_field_and_no_value() {
    invalid(
        json!({"filter": {"field": "title", "op": "is_null"}}),
        "nullable",
    );
    invalid(
        json!({"filter": {"field": "note", "op": "is_null", "value": 1}}),
        "no value",
    );
    ok(json!({"filter": {"field": "note", "op": "is_null"}}));
}

#[test]
fn the_adr_body_with_widgets_fields_validates() {
    let v = ok(json!({
        "filter": {"and": [
            {"field": "status", "op": "in", "value": ["todo", "doing"]},
            {"or": [{"field": "assignee", "op": "eq", "value": "@me"},
                    {"field": "assignee", "op": "is_null"}]},
            {"field": "labels", "op": "contains_any", "value": ["pricing"]},
            {"field": "due_on", "op": "lt", "value": {"relative": "+7d"}},
            {"field": "linked", "op": "has", "value": {"kind": "discussed_in", "ref": "M-41"}}
        ]},
        "text": "pricing page",
        "sort": [{"field": "priority", "dir": "desc"}, {"field": "created_at", "dir": "desc"}],
        "group_by": {"field": "status", "per_group_limit": 25},
        "limit": 50
    }));
    assert_eq!(v.text.as_deref(), Some("pricing page"));
    assert_eq!(v.sort.len(), 2);
    assert_eq!(v.group_by.as_ref().unwrap().field.name, "status");
    assert_eq!(v.limit.get(), 50);
    // The refs that need resolving: the linked target only (M-41).
    assert_eq!(v.refs.len(), 1);
    assert_eq!(v.refs[0].to_string(), "M-41");
}

// ---- unknown fields, value types ----------------------------------------------------------

#[test]
fn an_unknown_field_lists_the_valid_ones() {
    let err = invalid(cond("bogus", "eq", &json!("x")), "bogus");
    let detail = err.problem().detail.clone().unwrap();
    assert!(
        detail.contains("status") && detail.contains("linked"),
        "{detail}"
    );
    let valid = err.problem().extensions().get("valid_fields").unwrap();
    let valid: Vec<&str> = valid
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(valid.contains(&"status") && valid.contains(&"title") && valid.contains(&"linked"));
    assert_eq!(err.problem().errors[0].pointer, "/filter/field");
    // Sort and group_by too.
    let err = invalid(json!({"sort": [{"field": "bogus"}]}), "bogus");
    assert!(err.problem().extensions().contains_key("valid_fields"));
    invalid(json!({"group_by": {"field": "bogus"}}), "bogus");
}

#[rstest]
#[case::number_gets_a_string(cond("priority", "eq", &json!("x")), "integer")]
#[case::number_gets_a_float(cond("priority", "eq", &json!(1.5)), "integer")]
#[case::number_gets_a_bool(cond("priority", "eq", &json!(true)), "integer")]
#[case::date_month_13(cond("due_on", "eq", &json!("2026-13-01")), "date")]
#[case::date_with_time(cond("due_on", "eq", &json!("2026-01-01T00:00:00Z")), "date")]
#[case::date_gets_a_number(cond("due_on", "eq", &json!(20_260_101)), "date")]
#[case::instant_without_zone(cond("created_at", "eq", &json!("2026-01-01T00:00:00")), "RFC 3339")]
#[case::instant_date_only(cond("created_at", "eq", &json!("2026-01-01")), "RFC 3339")]
#[case::enum_undeclared(cond("status", "eq", &json!("nope")), "nope")]
#[case::enum_undeclared_in_list(cond("status", "in", &json!(["todo", "nope"])), "nope")]
#[case::between_three_items(cond("priority", "between", &json!([1, 2, 3])), "two")]
#[case::between_one_item(cond("priority", "between", &json!([1])), "two")]
#[case::between_not_a_list(cond("priority", "between", &json!(1)), "two")]
#[case::between_bad_item(cond("priority", "between", &json!([1, "x"])), "integer")]
#[case::handle(cond("assignee", "eq", &json!("@maria")), "@maria")]
#[case::user_not_uuid(cond("assignee", "eq", &json!("maria")), "user")]
#[case::ref_bad_syntax(cond("gadget", "eq", &json!("not a ref")), "reference")]
#[case::ref_wrong_prefix(cond("gadget", "eq", &json!("WG-1")), "GD")]
#[case::ref_with_child(cond("gadget", "eq", &json!("GD-1/c-2")), "GD")]
#[case::relative_on_text(cond("title", "eq", &json!({"relative": "today"})), "relative")]
#[case::relative_on_number(cond("priority", "lt", &json!({"relative": "today"})), "relative")]
#[case::relative_bad_grammar(cond("due_on", "lt", &json!({"relative": "next week"})), "relative")]
#[case::list_where_scalar(cond("title", "eq", &json!(["a"])), "string")]
#[case::scalar_where_list(cond("status", "in", &json!("todo")), "list")]
#[case::empty_list(cond("status", "in", &json!([])), "at least one")]
#[case::array_item_not_string(cond("labels", "contains_any", &json!([1])), "string")]
#[case::missing_value(json!({"filter": {"field": "title", "op": "eq"}}), "value")]
#[case::has_without_link(cond("linked", "has", &json!("WG-1")), "kind")]
#[case::is_empty_with_value(cond("labels", "is_empty", &json!(1)), "no value")]
#[case::empty_group(json!({"filter": {"and": []}}), "at least one")]
fn bad_values_are_invalid_query(#[case] body: Value, #[case] needle: &str) {
    invalid(body, needle);
}

#[test]
fn good_values_resolve_to_typed_operands() {
    let v = ok(json!({"filter": {"and": [
        {"field": "assignee", "op": "eq", "value": "@me"},
        {"field": "assignee", "op": "in", "value": ["@me", "00000000-0000-0000-0000-000000000042"]},
        {"field": "priority", "op": "between", "value": [1, 5]},
        {"field": "due_on", "op": "lt", "value": {"relative": "+7d"}},
        {"field": "due_on", "op": "gte", "value": "2026-11-05"},
        {"field": "created_at", "op": "gt", "value": "2026-11-05T10:00:00+02:00"},
        {"field": "gadget", "op": "eq", "value": "gd-7"},
        {"field": "status", "op": "neq", "value": "done"}
    ]}}));
    let ValidFilter::And(children) = v.filter.as_ref().unwrap() else {
        panic!("and")
    };
    let operand = |i: usize| match &children[i] {
        ValidFilter::Condition(c) => c.operand.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(operand(0), Operand::One(Typed::User(me())));
    let Operand::Many(items) = operand(1) else {
        panic!("many")
    };
    assert_eq!(items[0], Typed::User(me()));
    assert!(matches!(items[1], Typed::User(_)));
    assert_eq!(operand(2), Operand::Range(Typed::Int(1), Typed::Int(5)));
    assert!(matches!(operand(3), Operand::One(Typed::Relative(_))));
    assert_eq!(
        operand(4),
        Operand::One(Typed::Date("2026-11-05".parse().unwrap()))
    );
    // Offsets are normalised to UTC.
    assert_eq!(
        operand(5),
        Operand::One(Typed::Instant("2026-11-05T08:00:00Z".parse().unwrap()))
    );
    assert!(matches!(operand(6), Operand::One(Typed::Ref(_))));
    assert_eq!(operand(7), Operand::One(Typed::Text("done".into())));
    // Refs to resolve: the gadget only.
    assert_eq!(v.refs.len(), 1);
    assert_eq!(v.refs[0].to_string(), "GD-7");
}

#[test]
fn conditions_carry_their_field_and_the_linked_target() {
    let v = ok(json!({"filter": {"and": [
        {"field": "priority", "op": "gt", "value": 1},
        {"field": "linked", "op": "has", "value": {"kind": "relates_to", "ref": "WG-1"}}
    ]}}));
    let ValidFilter::And(children) = v.filter.as_ref().unwrap() else {
        panic!()
    };
    let ValidFilter::Condition(a) = &children[0] else {
        panic!()
    };
    let Target::Field(f) = &a.target else {
        panic!()
    };
    assert_eq!(
        (f.name, f.sql, f.nullable),
        ("priority", "w.priority", true)
    );
    let ValidFilter::Condition(b) = &children[1] else {
        panic!()
    };
    assert_eq!(b.target, Target::Linked);
    assert!(matches!(b.operand, Operand::Link { .. }));
}

#[test]
fn linked_is_rejected_when_the_registry_does_not_allow_it() {
    use wrapt_http::query::{Field, FieldType};
    let r = FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
        .id_column("w.id")
        .field(Field::new("title", FieldType::Text, "w.title"))
        .build()
        .unwrap();
    let q = request(cond(
        "linked",
        "has",
        &json!({"kind": "relates_to", "ref": "WG-1"}),
    ));
    let err = r.validate(&q, me()).unwrap_err();
    assert_invalid(&err);
}

// ---- text, sort, group, total, lifecycle --------------------------------------------------

#[test]
fn text_needs_text_search_expressions() {
    use wrapt_http::query::{Field, FieldType};
    let r = FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
        .id_column("w.id")
        .field(Field::new("title", FieldType::Text, "w.title"))
        .build()
        .unwrap();
    let err = r
        .validate(&request(json!({"text": "pricing"})), me())
        .unwrap_err();
    assert_invalid(&err);
    assert!(ok(json!({"text": "pricing"})).text.is_some());
    assert_eq!(ok(json!({"text": "   "})).text, None);
}

#[test]
fn sort_rules() {
    invalid(json!({"sort": [{"field": "note"}]}), "not sortable");
    invalid(json!({"sort": [{"field": "labels"}]}), "not sortable");
    let four = json!([
        {"field": "title"}, {"field": "status"}, {"field": "priority"}, {"field": "due_on"}
    ]);
    ok(json!({"sort": four}));
    invalid(
        json!({"sort": [{"field": "title"}, {"field": "status"}, {"field": "priority"},
                        {"field": "due_on"}, {"field": "created_at"}]}),
        "at most 4",
    );
    invalid(
        json!({"sort": [{"field": "title"}, {"field": "title", "dir": "desc"}]}),
        "more than once",
    );
    // Empty sort: the registry's default.
    let v = ok(json!({}));
    assert_eq!(v.sort.len(), 1);
    assert_eq!(v.sort[0].field.name, "created_at");
    assert_eq!(v.sort[0].dir, wrapt_core::query::SortDir::Desc);
    // Sort keys carry type and nullability.
    let v = ok(json!({"sort": [{"field": "priority", "dir": "asc"}]}));
    assert!(v.sort[0].field.nullable);
}

#[test]
fn group_by_and_totals() {
    invalid(json!({"group_by": {"field": "title"}}), "not groupable");
    invalid(
        json!({"group_by": {"field": "created_at"}}),
        "not groupable",
    );
    invalid(json!({"group_by": {"field": "labels"}}), "not groupable");
    invalid(
        json!({"group_by": {"field": "status"}, "include_total": true}),
        "include_total",
    );
    let v = ok(json!({"group_by": {"field": "status", "per_group_limit": 10}, "limit": 20}));
    let g = v.group_by.unwrap();
    assert_eq!(g.field.name, "status");
    assert_eq!(g.per_group_limit.get(), 10);
    assert_eq!(g.group_key, None);
    assert!(ok(json!({"include_total": true})).include_total);
    // group_key: absent / null group / a value.
    let v = ok(json!({"group_by": {"field": "priority", "group_key": null}}));
    assert_eq!(v.group_by.unwrap().group_key, Some(None));
    let v = ok(json!({"group_by": {"field": "status", "group_key": "doing"}}));
    assert_eq!(
        v.group_by.unwrap().group_key,
        Some(Some(Typed::Text("doing".into())))
    );
    invalid(
        json!({"group_by": {"field": "status", "group_key": null}}),
        "null",
    );
    invalid(
        json!({"group_by": {"field": "status", "group_key": "nope"}}),
        "nope",
    );
}

#[test]
fn structural_limits_still_apply() {
    let many: Vec<Value> = (0..21)
        .map(|_| json!({"field": "status", "op": "eq", "value": "todo"}))
        .collect();
    invalid(json!({"filter": {"and": many}}), "conditions");
}

#[test]
fn the_cursor_is_kept_encoded() {
    let v = ok(json!({"cursor": "abc"}));
    assert_eq!(v.cursor.unwrap().as_str(), "abc");
}

#[test]
fn filtering_on_the_lifecycle_column_is_flagged() {
    assert!(!ok(json!({})).filters_lifecycle_column);
    assert!(!ok(cond("status", "eq", &json!("todo"))).filters_lifecycle_column);
    assert!(
        ok(json!({"filter": {"field": "archived_at", "op": "is_null"}})).filters_lifecycle_column
    );
    assert!(
        ok(json!({"filter": {"and": [
            {"field": "status", "op": "eq", "value": "todo"},
            {"or": [{"field": "archived_at", "op": "is_null"},
                    {"field": "archived_at", "op": "gt", "value": "2026-01-01T00:00:00Z"}]}
        ]}}))
        .filters_lifecycle_column
    );
    // Sorting by it is not filtering on it.
    assert!(!ok(json!({"sort": [{"field": "archived_at"}]})).filters_lifecycle_column);
}

// ---- the text DSL -------------------------------------------------------------------------

fn parse(q: &str) -> (Option<Filter>, Option<String>) {
    dsl::parse(q, reg()).unwrap_or_else(|e| panic!("{q:?} should parse: {e}"))
}

fn filter(v: Value) -> Option<Filter> {
    Some(serde_json::from_value(v).unwrap())
}

fn parse_err(q: &str) -> String {
    let err = dsl::parse(q, reg()).expect_err(q);
    use wrapt_core::HasErrorCode;
    assert_eq!(err.error_code(), ErrorCode::InvalidQuery);
    err.message().to_owned()
}

#[test]
fn the_adr_example_with_widgets_fields() {
    let (f, text) =
        parse(r#"status:todo,doing assignee:@me -gadget:GD-1 due_on<+7d "pricing page""#);
    assert_eq!(
        f,
        filter(json!({"and": [
            {"field": "status", "op": "in", "value": ["todo", "doing"]},
            {"field": "assignee", "op": "eq", "value": "@me"},
            {"field": "gadget", "op": "neq", "value": "GD-1"},
            {"field": "due_on", "op": "lt", "value": {"relative": "+7d"}}
        ]}))
    );
    assert_eq!(text.as_deref(), Some("pricing page"));
}

#[rstest]
#[case("-status:done", json!({"field": "status", "op": "neq", "value": "done"}))]
#[case("-status:todo,doing", json!({"field": "status", "op": "not_in", "value": ["todo", "doing"]}))]
#[case("-assignee:@me", json!({"field": "assignee", "op": "neq", "value": "@me"}))]
#[case("-assignee:@me,00000000-0000-0000-0000-000000000042",
       json!({"field": "assignee", "op": "not_in",
              "value": ["@me", "00000000-0000-0000-0000-000000000042"]}))]
#[case("-gadget:GD-1,GD-2", json!({"field": "gadget", "op": "not_in", "value": ["GD-1", "GD-2"]}))]
#[case("status:done", json!({"field": "status", "op": "eq", "value": "done"}))]
#[case("title:pricing", json!({"field": "title", "op": "contains", "value": "pricing"}))]
#[case("priority:3", json!({"field": "priority", "op": "eq", "value": 3}))]
#[case("priority:-3", json!({"field": "priority", "op": "eq", "value": -3}))]
#[case("labels:mkt,ops", json!({"field": "labels", "op": "contains_any", "value": ["mkt", "ops"]}))]
#[case("labels:mkt", json!({"field": "labels", "op": "contains_any", "value": ["mkt"]}))]
#[case("title:a,b", json!({"or": [
    {"field": "title", "op": "contains", "value": "a"},
    {"field": "title", "op": "contains", "value": "b"}]}))]
#[case("priority:1,2", json!({"or": [
    {"field": "priority", "op": "eq", "value": 1},
    {"field": "priority", "op": "eq", "value": 2}]}))]
fn terms_map_to_conditions(#[case] q: &str, #[case] expected: Value) {
    assert_eq!(parse(q), (filter(expected), None), "{q}");
}

#[rstest]
#[case("-title:x", "title")]
#[case("-priority:3", "priority")]
#[case("-due_on:2026-01-01", "due_on")]
#[case("-created_at<2026-01-01T00:00:00Z", "created_at")]
fn negation_without_a_negative_operator_is_invalid_query(#[case] q: &str, #[case] field: &str) {
    let message = parse_err(q);
    assert!(message.contains(field), "{message}");
    assert!(message.contains("negat"), "{message}");
}

#[rstest]
#[case("priority>=3", "gte", json!(3))]
#[case("priority<=10", "lte", json!(10))]
#[case("priority>1", "gt", json!(1))]
#[case("priority<5", "lt", json!(5))]
#[case("priority<-5", "lt", json!(-5))]
#[case("due_on>=2026-01-01", "gte", json!("2026-01-01"))]
#[case("due_on<start_of_month", "lt", json!({"relative": "start_of_month"}))]
#[case("due_on>today", "gt", json!({"relative": "today"}))]
#[case("created_at>-7d", "gt", json!({"relative": "-7d"}))]
#[case("created_at<=2026-01-01T10:00:00Z", "lte", json!("2026-01-01T10:00:00Z"))]
fn comparisons(#[case] q: &str, #[case] op: &str, #[case] value: Value) {
    let field = q.split(['<', '>']).next().unwrap();
    assert_eq!(
        parse(q),
        (
            filter(json!({"field": field, "op": op, "value": value})),
            None
        ),
        "{q}"
    );
}

#[test]
fn quoting_and_escapes() {
    assert_eq!(
        parse(r#"title:"hello world""#),
        (
            filter(json!({"field": "title", "op": "contains", "value": "hello world"})),
            None
        )
    );
    assert_eq!(
        parse(r#"title:"say \"hi\" \\ bye""#),
        (
            filter(json!({"field": "title", "op": "contains", "value": r#"say "hi" \ bye"#})),
            None
        )
    );
    assert_eq!(
        parse(r#"title:a,"b c","d,e""#),
        (
            filter(json!({"or": [
                {"field": "title", "op": "contains", "value": "a"},
                {"field": "title", "op": "contains", "value": "b c"},
                {"field": "title", "op": "contains", "value": "d,e"}]})),
            None
        )
    );
    assert_eq!(
        parse(r#"status:"todo""#),
        (
            filter(json!({"field": "status", "op": "eq", "value": "todo"})),
            None
        )
    );
    // Quoted text words and bare words join into the free text.
    assert_eq!(
        parse(r#"pricing "the page" now"#),
        (None, Some("pricing the page now".into()))
    );
    assert_eq!(parse(r#""say \"hi\"""#), (None, Some(r#"say "hi""#.into())));
    // Not a field: capitalised or without a separator stay words.
    assert_eq!(
        parse("Status:todo -x done"),
        (None, Some("Status:todo -x done".into()))
    );
    assert_eq!(parse(""), (None, None));
    assert_eq!(parse("   \t "), (None, None));
    assert_eq!(
        parse(r#"title:"""#),
        (
            filter(json!({"field": "title", "op": "contains", "value": ""})),
            None
        )
    );
}

#[test]
fn errors_give_the_position() {
    let m = parse_err("bogus:x");
    assert!(m.contains("bogus") && m.contains("position 0"), "{m}");
    assert!(
        m.contains("status") && m.contains("labels"),
        "valid fields listed: {m}"
    );
    let m = parse_err("status:todo -bogus:x");
    assert!(m.contains("bogus") && m.contains("position 12"), "{m}");
    let m = parse_err(r#"status:todo "abc"#);
    assert!(
        m.contains("unterminated") && m.contains("position 12"),
        "{m}"
    );
    let m = parse_err(r#"title:"abc"#);
    assert!(
        m.contains("unterminated") && m.contains("position 6"),
        "{m}"
    );
    let m = parse_err("status:");
    assert!(m.contains("empty") && m.contains("position 7"), "{m}");
    let m = parse_err("status:todo,,doing");
    assert!(m.contains("empty"), "{m}");
    let m = parse_err("priority:abc");
    assert!(m.contains("priority") && m.contains("integer"), "{m}");
    let m = parse_err("priority<1,2");
    assert!(m.contains("one value"), "{m}");
    let m = parse_err("title<3");
    assert!(m.contains("title") && m.contains("comparison"), "{m}");
    let m = parse_err("linked:WG-1");
    assert!(m.contains("linked") && m.contains("JSON"), "{m}");
    let m = parse_err(r#"title:"a\qb""#);
    assert!(m.contains("escape"), "{m}");
    let m = parse_err(r#""abc"def"#);
    assert!(m.contains("position 5"), "{m}");
}

#[test]
fn print_the_representable_subset() {
    let p = |v: Value| dsl::print(&serde_json::from_value::<Filter>(v).unwrap());
    assert_eq!(
        p(json!({"and": [
            {"field": "status", "op": "in", "value": ["todo", "doing"]},
            {"field": "assignee", "op": "eq", "value": "@me"},
            {"field": "gadget", "op": "neq", "value": "GD-1"},
            {"field": "due_on", "op": "lt", "value": {"relative": "+7d"}}
        ]}))
        .as_deref(),
        Some("status:todo,doing assignee:@me -gadget:GD-1 due_on<+7d")
    );
    assert_eq!(
        p(json!({"field": "title", "op": "contains", "value": "a b"})).as_deref(),
        Some(r#"title:"a b""#)
    );
    assert_eq!(
        p(json!({"field": "priority", "op": "gte", "value": 3})).as_deref(),
        Some("priority>=3")
    );
    assert_eq!(
        p(json!({"field": "price", "op": "eq", "value": 1.5})).as_deref(),
        Some("price:1.5")
    );
    assert_eq!(
        p(json!({"or": [
            {"field": "priority", "op": "eq", "value": 1},
            {"field": "priority", "op": "eq", "value": 2}]}))
        .as_deref(),
        Some("priority:1,2")
    );
    // Not representable.
    for v in [
        json!({"field": "note", "op": "is_null"}),
        json!({"field": "priority", "op": "between", "value": [1, 2]}),
        json!({"field": "linked", "op": "has", "value": {"kind": "k", "ref": "WG-1"}}),
        json!({"field": "title", "op": "starts_with", "value": "x"}),
        json!({"field": "labels", "op": "contains_all", "value": ["x"]}),
        json!({"or": [
            {"field": "priority", "op": "eq", "value": 1},
            {"field": "title", "op": "contains", "value": "x"}]}),
        json!({"and": [{"or": [
            {"field": "title", "op": "contains", "value": "a"},
            {"and": [{"field": "title", "op": "contains", "value": "b"}]}]}]}),
        json!({"and": []}),
    ] {
        assert_eq!(p(v.clone()), None, "{v}");
    }
}

// ---- ListQuery::into_request ----------------------------------------------------------------

#[test]
fn into_request_applies_the_dsl_to_q() {
    let list = ListQuery::parse("q=status%3Adone%20pricing&sort=-priority&limit=20").unwrap();
    let r = list.into_request(reg()).unwrap();
    assert_eq!(
        r.filter,
        filter(json!({"field": "status", "op": "eq", "value": "done"}))
    );
    assert_eq!(r.text.as_deref(), Some("pricing"));
    assert_eq!(r.sort.len(), 1);
    assert_eq!(r.limit.get(), 20);
    reg().validate(&r, me()).unwrap();

    let r = ListQuery::parse("limit=5")
        .unwrap()
        .into_request(reg())
        .unwrap();
    assert_eq!((r.filter, r.text), (None, None));

    let err = ListQuery::parse("q=bogus%3Ax")
        .unwrap()
        .into_request(reg())
        .unwrap_err();
    assert_invalid(&err);
    assert!(err.problem().detail.clone().unwrap().contains("bogus"));
    let err = ListQuery::parse("q=-title%3Ax")
        .unwrap()
        .into_request(reg())
        .unwrap_err();
    assert_invalid(&err);
}

// ---- property tests -------------------------------------------------------------------------

fn text_value() -> impl Strategy<Value = String> {
    prop_oneof![
        "[a-zA-Z0-9]{1,8}",
        "[a-z ]{0,8}",
        "[a-z \"\\\\,:<>+@_-]{0,10}",
        "\\PC{0,8}",
    ]
}

fn enum_value() -> impl Strategy<Value = String> {
    prop::sample::select(vec!["todo", "doing", "done"]).prop_map(str::to_owned)
}

fn user_value() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("@me".to_owned()),
        (0u128..1000).prop_map(|n| uuid::Uuid::from_u128(n).to_string()),
    ]
}

fn ref_value() -> impl Strategy<Value = String> {
    (1u32..500).prop_map(|n| format!("GD-{n}"))
}

fn comparison_op() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec!["lt", "lte", "gt", "gte"])
}

fn date_value() -> impl Strategy<Value = Value> {
    prop_oneof![
        (1u32..13, 1u32..29).prop_map(|(m, d)| json!(format!("2026-{m:02}-{d:02}"))),
        prop::sample::select(vec![
            "today",
            "tomorrow",
            "start_of_week",
            "+7d",
            "-2w",
            "+1m",
            "-1y"
        ])
        .prop_map(|r| json!({"relative": r})),
    ]
}

fn c(field: &str, op: &str, value: Value) -> Filter {
    serde_json::from_value(json!({"field": field, "op": op, "value": value})).unwrap()
}

fn or_of(field: &str, op: &str, values: Vec<Value>) -> Filter {
    Filter::Or {
        or: values.into_iter().map(|v| c(field, op, v)).collect(),
    }
}

/// A filter the DSL can represent, consistent with the widgets registry's types.
fn representable_term() -> impl Strategy<Value = Filter> {
    let many = |s: BoxedStrategy<String>| prop::collection::vec(s, 2..4);
    prop_oneof![
        enum_value().prop_map(|v| c("status", "eq", json!(v))),
        enum_value().prop_map(|v| c("status", "neq", json!(v))),
        many(enum_value().boxed()).prop_map(|v| c("status", "in", json!(v))),
        many(enum_value().boxed()).prop_map(|v| c("status", "not_in", json!(v))),
        user_value().prop_map(|v| c("assignee", "eq", json!(v))),
        user_value().prop_map(|v| c("assignee", "neq", json!(v))),
        many(user_value().boxed()).prop_map(|v| c("assignee", "not_in", json!(v))),
        ref_value().prop_map(|v| c("gadget", "neq", json!(v))),
        many(ref_value().boxed()).prop_map(|v| c("gadget", "in", json!(v))),
        (comparison_op(), any::<i32>()).prop_map(|(op, n)| c("priority", op, json!(n))),
        any::<i32>().prop_map(|n| c("priority", "eq", json!(n))),
        prop::collection::vec(any::<i32>(), 2..4).prop_map(|v| or_of(
            "priority",
            "eq",
            v.into_iter().map(|n| json!(n)).collect()
        )),
        (comparison_op(), date_value()).prop_map(|(op, v)| c("due_on", op, v)),
        text_value().prop_map(|v| c("title", "contains", json!(v))),
        prop::collection::vec(text_value(), 2..4).prop_map(|v| or_of(
            "title",
            "contains",
            v.into_iter().map(|s| json!(s)).collect()
        )),
        prop::collection::vec(text_value(), 1..4).prop_map(|v| c(
            "labels",
            "contains_any",
            json!(v)
        )),
    ]
}

fn representable_filter() -> impl Strategy<Value = Filter> {
    prop::collection::vec(representable_term(), 1..5).prop_map(|mut terms| {
        if terms.len() == 1 {
            terms.remove(0)
        } else {
            Filter::And { and: terms }
        }
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn parse_of_print_is_the_identity(f in representable_filter()) {
        let printed = dsl::print(&f).expect("generated filters are representable");
        let (back, text) = dsl::parse(&printed, reg())
            .unwrap_or_else(|e| panic!("{printed:?} should parse: {e}"));
        prop_assert_eq!(text, None);
        prop_assert_eq!(back, Some(f), "printed as {}", printed);
    }

    #[test]
    fn parse_never_panics(s in prop_oneof![
        any::<String>(),
        "[a-z_:<>=+\\-@\",\\\\ ]{0,40}",
        "(status|priority|title|labels|linked|due_on)[:<>]?[-+a-z0-9\",\\\\ ]{0,12}",
    ]) {
        let _ = dsl::parse(&s, reg());
    }
}

fn extension_registry() -> FieldRegistry {
    use wrapt_http::query::{Field, FieldType};
    FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
        .id_column("w.id")
        .field(Field::new("blocked", FieldType::Bool, "FALSE"))
        .field(
            Field::new(
                "custom.kind",
                FieldType::Enum(&["bug", "feature"]),
                "w.status",
            )
            .sortable()
            .groupable(),
        )
        .field(Field::new("custom.expected_effect", FieldType::Number, "w.priority").sortable())
        .build()
        .unwrap()
}

#[test]
fn bool_and_custom_dsl_tokens_parse_validate_and_print() {
    let registry = extension_registry();
    for (text, expected) in [
        (
            "custom.kind:bug",
            json!({"field": "custom.kind", "op": "eq", "value": "bug"}),
        ),
        (
            "-custom.kind:bug",
            json!({"field": "custom.kind", "op": "neq", "value": "bug"}),
        ),
        (
            "custom.expected_effect>2",
            json!({"field": "custom.expected_effect", "op": "gt", "value": 2}),
        ),
        (
            "blocked:true",
            json!({"field": "blocked", "op": "eq", "value": true}),
        ),
        (
            "blocked:false",
            json!({"field": "blocked", "op": "eq", "value": false}),
        ),
        (
            "-blocked:true",
            json!({"field": "blocked", "op": "neq", "value": true}),
        ),
        (
            "-blocked:false",
            json!({"field": "blocked", "op": "neq", "value": false}),
        ),
    ] {
        let (filter, free_text) = dsl::parse(text, &registry).unwrap();
        assert_eq!(free_text, None);
        assert_eq!(
            serde_json::to_value(filter.as_ref().unwrap()).unwrap(),
            expected
        );
        assert_eq!(dsl::print(filter.as_ref().unwrap()).as_deref(), Some(text));
        registry
            .validate(
                &QueryRequest {
                    filter,
                    ..QueryRequest::default()
                },
                me(),
            )
            .unwrap();
    }
    for text in [
        "blocked:yes",
        "blocked:1",
        "blocked:null",
        "blocked:TRUE",
        "blocked:true,false",
        "-blocked:yes",
        "blocked>true",
        "blocked:",
        "blocked:true,",
        "blocked<true,false",
    ] {
        let error = dsl::parse(text, &registry).unwrap_err();
        use wrapt_core::HasErrorCode;
        assert_eq!(error.error_code(), ErrorCode::InvalidQuery);
        assert!(error.message().contains("blocked"), "{error}");
    }
}

#[test]
fn bool_json_accepts_only_boolean_eq_and_neq_and_names_bad_values() {
    let registry = extension_registry();
    for op in ["eq", "neq"] {
        for value in [json!(true), json!(false)] {
            let q = registry
                .validate(&request(cond("blocked", op, &value)), me())
                .unwrap();
            let Some(ValidFilter::Condition(c)) = q.filter else {
                panic!("condition");
            };
            assert_eq!(
                c.operand,
                Operand::One(Typed::Bool(value.as_bool().unwrap()))
            );
        }
        for value in [
            json!("true"),
            json!(1),
            Value::Null,
            json!([]),
            json!({"relative": "today"}),
        ] {
            let error = registry
                .validate(&request(cond("blocked", op, &value)), me())
                .unwrap_err();
            assert_invalid(&error);
            assert!(error.problem().detail.as_ref().unwrap().contains("blocked"));
        }
    }
    for op in ALL_OPS
        .into_iter()
        .filter(|op| !matches!(op, Op::Eq | Op::Neq))
    {
        let error = registry
            .validate(&request(cond("blocked", &op_name(op), &json!(true))), me())
            .unwrap_err();
        assert_invalid(&error);
    }
    for body in [
        json!({"sort": [{"field": "blocked"}]}),
        json!({"group_by": {"field": "blocked"}}),
    ] {
        assert_invalid(&registry.validate(&request(body), me()).unwrap_err());
    }
}

#[test]
fn custom_fields_work_in_json_sort_grouping_and_get_sort_lists() {
    let registry = extension_registry();
    let body = json!({"filter": {"field": "custom.kind", "op": "eq", "value": "bug"}, "sort": [{"field": "custom.kind"}], "group_by": {"field": "custom.kind", "group_key": "bug"}});
    let q = registry.validate(&request(body), me()).unwrap();
    assert_eq!(q.sort[0].field.name, "custom.kind");
    assert_eq!(q.group_by.unwrap().field.name, "custom.kind");
    let get = ListQuery::parse("q=custom.kind%3Abug&sort=-custom.kind,custom.expected_effect")
        .unwrap()
        .into_request(&registry)
        .unwrap();
    let q = registry.validate(&get, me()).unwrap();
    assert_eq!(q.sort[0].field.name, "custom.kind");
    assert_eq!(q.sort[0].dir, wrapt_core::query::SortDir::Desc);
    assert_eq!(q.sort[1].field.name, "custom.expected_effect");
}

#[test]
fn negated_arrays_parse_print_and_validate_contains_none() {
    for text in [
        "-labels:bug",
        "-labels:bug,chore",
        "-labels:\"two words\",bug",
    ] {
        let (f, free) = dsl::parse(text, reg()).unwrap();
        assert!(free.is_none());
        let f = f.unwrap();
        let wire = serde_json::to_value(&f).unwrap();
        assert_eq!(wire["op"], "contains_none");
        assert_eq!(dsl::print(&f).as_deref(), Some(text));
        reg()
            .validate(
                &QueryRequest {
                    filter: Some(f),
                    ..QueryRequest::default()
                },
                me(),
            )
            .unwrap();
    }
    for value in [json!([]), json!([1]), json!([false]), json!("bug")] {
        invalid(
            cond("labels", "contains_none", &value),
            if value.is_array() && value.as_array().unwrap().is_empty() {
                "at least one"
            } else if value.is_array() {
                "string"
            } else {
                "list"
            },
        );
    }
    invalid(
        cond("title", "contains_none", &json!(["bug"])),
        "does not apply",
    );
}

#[test]
fn end_of_week_round_trips_through_the_dsl() {
    let registry = FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
        .id_column("w.id")
        .field(wrapt_http::query::Field::new(
            "due",
            wrapt_http::query::FieldType::Date,
            "w.due_on",
        ))
        .build()
        .unwrap();
    let parsed = dsl::parse("due<=end_of_week", &registry).unwrap();
    assert_eq!(
        serde_json::to_value(&parsed.0).unwrap(),
        json!({"field": "due", "op": "lte", "value": {"relative": "end_of_week"}})
    );
    let printed = dsl::print(parsed.0.as_ref().unwrap()).unwrap();
    assert_eq!(printed, "due<=end_of_week");
    assert_eq!(dsl::parse(&printed, &registry).unwrap(), parsed);
}

fn decimal_registry() -> FieldRegistry {
    use wrapt_http::query::{Field, FieldType};
    FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
        .id_column("w.id")
        .field(
            Field::new("price", FieldType::Decimal, "w.priority::numeric")
                .nullable()
                .sortable(),
        )
        .field(Field::new("integer", FieldType::Number, "w.priority"))
        .build()
        .unwrap()
}

#[test]
fn decimal_json_numbers_canonicalize_and_other_types_and_operators_fail() {
    let r = decimal_registry();
    for (value, text) in [
        (json!(2), "2".to_owned()),
        (serde_json::from_str("2.50").unwrap(), "2.5".to_owned()),
        (json!(1e-7), "1e-7".to_owned()),
        (json!(-0.0), "-0.0".to_owned()),
        (
            json!(f64::MAX),
            serde_json::Number::from_f64(f64::MAX).unwrap().to_string(),
        ),
        (
            json!(f64::MIN_POSITIVE),
            serde_json::Number::from_f64(f64::MIN_POSITIVE)
                .unwrap()
                .to_string(),
        ),
    ] {
        let q = r
            .validate(&request(cond("price", "eq", &value)), me())
            .unwrap();
        let Some(ValidFilter::Condition(c)) = q.filter else {
            panic!("condition")
        };
        assert_eq!(c.operand, Operand::One(Typed::Decimal(text)));
    }
    for value in [
        json!("2.5"),
        json!(false),
        Value::Null,
        json!([]),
        json!({"relative": "today"}),
    ] {
        let err = r
            .validate(&request(cond("price", "eq", &value)), me())
            .unwrap_err();
        assert_invalid(&err);
        assert!(err.problem().detail.as_ref().unwrap().contains("price"));
    }
    for op in ALL_OPS {
        let value = match op {
            Op::Between => json!([-1.25, 2.5]),
            Op::IsNull => Value::Null,
            _ => json!(2.5),
        };
        let result = r.validate(&request(cond("price", &op_name(op), &value)), me());
        if matches!(
            op,
            Op::Eq | Op::Lt | Op::Lte | Op::Gt | Op::Gte | Op::Between | Op::IsNull
        ) {
            result.unwrap();
        } else {
            assert_invalid(&result.unwrap_err());
        }
    }
    let non_null = FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
        .id_column("w.id")
        .field(wrapt_http::query::Field::new(
            "price",
            wrapt_http::query::FieldType::Decimal,
            "1::numeric",
        ))
        .build()
        .unwrap();
    assert_invalid(
        &non_null
            .validate(
                &request(json!({"filter": {"field": "price", "op": "is_null"}})),
                me(),
            )
            .unwrap_err(),
    );
    assert_invalid(
        &r.validate(&request(json!({"group_by": {"field": "price"}})), me())
            .unwrap_err(),
    );
}

#[test]
fn decimal_dsl_accepts_json_number_grammar_and_comma_equality() {
    let r = decimal_registry();
    for (text, expected) in [
        (
            "price>2.5",
            json!({"field": "price", "op": "gt", "value": 2.5}),
        ),
        (
            "price:0.25,0.5",
            json!({"or": [
                {"field": "price", "op": "eq", "value": 0.25},
                {"field": "price", "op": "eq", "value": 0.5}
            ]}),
        ),
        (
            "price<1e-7",
            json!({"field": "price", "op": "lt", "value": 1e-7}),
        ),
        (
            "price>=-2.5E+2",
            json!({"field": "price", "op": "gte", "value": -250.0}),
        ),
        (
            "price<=0",
            json!({"field": "price", "op": "lte", "value": 0}),
        ),
    ] {
        let parsed = dsl::parse(text, &r).unwrap();
        assert_eq!(parsed, (filter(expected), None));
        let printed = dsl::print(parsed.0.as_ref().unwrap()).unwrap();
        assert_eq!(dsl::parse(&printed, &r).unwrap(), parsed);
    }
}

#[test]
fn decimal_dsl_refuses_bad_or_nonfinite_numbers_with_field_and_position() {
    let r = decimal_registry();
    for bad in [
        "2.5.1", "1e", "01", ".5", "abc", "1e400", "+1", "-01", "1.", "NaN", "Infinity", "0x10",
    ] {
        let text = format!("word price>{bad}");
        let err = dsl::parse(&text, &r).unwrap_err();
        assert!(
            err.message().contains("price") && err.message().contains("position 5"),
            "{text}: {err}"
        );
    }
    for bad in [
        "price:",
        "price:0.5,",
        "price<0.5,1",
        "price:\"unterminated",
        "price:\" 1\"",
        "price:\"1 \"",
        "price:\"1\n\"",
    ] {
        let err = dsl::parse(bad, &r).unwrap_err();
        assert!(
            err.message().contains("price") && err.message().contains("position"),
            "{bad}: {err}"
        );
    }
    for bad in ["integer:2.5", "integer>1e3"] {
        assert!(
            dsl::parse(bad, &r)
                .unwrap_err()
                .message()
                .contains("integer")
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn decimal_finite_f64_canonicalization_and_dsl_round_trip(bits in any::<u64>(), op in prop::sample::select(vec!["eq", "lt", "lte", "gt", "gte"])) {
        let value = f64::from_bits(bits);
        prop_assume!(value.is_finite());
        let n = serde_json::Number::from_f64(value).unwrap();
        let r = decimal_registry();
        let f = c("price", op, Value::Number(n.clone()));
        let q = r.validate(&QueryRequest { filter: Some(f.clone()), ..QueryRequest::default() }, me()).unwrap();
        let Some(ValidFilter::Condition(condition)) = q.filter else { panic!("condition") };
        let Operand::One(Typed::Decimal(text)) = condition.operand else { panic!("decimal") };
        prop_assert_eq!(text.parse::<f64>().unwrap().to_bits(), value.to_bits());
        prop_assert_eq!(&text, &n.to_string());
        let printed = dsl::print(&f).unwrap();
        prop_assert_eq!(dsl::parse(&printed, &r).unwrap(), (Some(f), None));
        let comma = or_of("price", "eq", vec![Value::Number(n), json!(1e-7)]);
        let printed = dsl::print(&comma).unwrap();
        prop_assert_eq!(dsl::parse(&printed, &r).unwrap(), (Some(comma), None));
    }
}
