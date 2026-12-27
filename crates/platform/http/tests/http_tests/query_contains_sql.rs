//! `Field.contains_sql`: the array operators written as `EXISTS` probes (PF-03).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::query::QueryRequest;
use wrapt_graph::GraphRegistry;
use wrapt_http::query::{
    ContainsSql, Field, FieldRegistry, FieldType, QueryEnv, RegistryError, ResolvedRefs,
    compile_list,
};

const T: ContainsSql = ContainsSql {
    prefix: "EXISTS(SELECT 1 FROM fx.tag g WHERE g.item_id = w.id AND ",
    suffix: ")",
    value: "g.name",
    lowered: "lower(g.name)",
};

fn registry(field: Field) -> Result<FieldRegistry, RegistryError> {
    FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
        .id_column("w.id")
        .field(field)
        .build()
}

fn tags() -> FieldRegistry {
    registry(
        Field::new(
            "tags",
            FieldType::TextArray,
            "ARRAY(SELECT g.name FROM fx.tag g WHERE g.item_id = w.id)",
        )
        .contains_sql(T),
    )
    .unwrap()
}

fn sql(op: &str, values: &[&str]) -> String {
    let registry = tags();
    let body: Value = json!({"filter": {"field": "tags", "op": op, "value": values}});
    let request: QueryRequest = serde_json::from_value(body).unwrap();
    let me = UserId::from_uuid(Uuid::from_u128(7));
    let q = registry.validate(&request, me).unwrap();
    let viewer = Principal::new(
        UserId::from_uuid(Uuid::from_u128(1)),
        Role::Member,
        PrincipalKind::Session,
    );
    let graph = GraphRegistry::builder().build().unwrap();
    let refs = ResolvedRefs::new();
    let env = QueryEnv::new(
        &viewer,
        &graph,
        "2026-10-22T12:00:00Z".parse().unwrap(),
        &refs,
    );
    let sql = compile_list(&registry, &q, &env, "w.id")
        .unwrap()
        .sql()
        .as_str()
        .to_owned();
    let from = sql.find(" AND ").unwrap() + 5;
    sql[from..].split(" ORDER BY ").next().unwrap().to_owned()
}

#[test]
fn any_and_none_use_one_probe_with_exact_and_lowered_predicates() {
    let probe = |not: &str| {
        format!(
            "({not}{}g.name = ANY($4::text[]) AND lower(g.name) = ANY(ARRAY(SELECT lower(v) FROM unnest($5::text[]) v))))",
            T.prefix
        )
    };
    assert_eq!(sql("contains_any", &["A", "b"]), probe(""));
    assert_eq!(sql("contains_none", &["A", "b"]), probe("NOT "));
}

#[test]
fn all_uses_one_probe_per_value() {
    let one = |a: u8, b: u8| format!("{}g.name = ${a} AND lower(g.name) = lower(${b}))", T.prefix);
    assert_eq!(
        sql("contains_all", &["A", "b"]),
        format!("(({} AND {}))", one(4, 5), one(6, 7))
    );
}

#[test]
fn the_template_is_checked_at_registry_build() {
    let array = |t| Field::new("tags", FieldType::TextArray, "w.tags").contains_sql(t);
    assert!(registry(array(T)).is_ok());
    let bad = |t: ContainsSql| {
        matches!(
            registry(array(t)),
            Err(RegistryError::InvalidContainsSql(_))
        )
    };
    assert!(bad(ContainsSql { prefix: " ", ..T }));
    assert!(bad(ContainsSql { suffix: "", ..T }));
    assert!(bad(ContainsSql { value: "{me}", ..T }));
    let scalar = Field::new("title", FieldType::Text, "w.title").contains_sql(T);
    assert!(matches!(
        registry(scalar),
        Err(RegistryError::InvalidContainsSql(_))
    ));
}
