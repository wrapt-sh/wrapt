//! Guards for the `jsonb_key` containment hints on company custom fields (db-capacity-reads T4).
//! A hint is only safe while every stored value is validated, and validation skips a field hidden
//! by `visible_if` (wrapt_core::fields::validate). The definitions are data, so these tests pin the
//! shipped seeds; they pass on the shipped migrations and fail when a definition changes.

use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use wrapt_core::query::QueryRequest;
use wrapt_crm::plan_testing::companies;
use wrapt_http::query::{QueryEnv, ResolvedRefs, compile_list};

use crate::support::{Fx, cmd, member, user};

const HINTED: [(&str, &str); 5] = [
    ("use_cases", "multi_select"),
    ("industry", "multi_select"),
    ("regions", "multi_select"),
    ("languages", "multi_select"),
    ("existing_customer", "checkbox"),
];

/// Every definition of `key` must be of `ty` without `visible_if`; returns how many exist.
async fn check(pool: &PgPool, key: &str, ty: &str) -> usize {
    let defs: Vec<(String, bool)> = sqlx::query_as(
        "SELECT type, options ? 'visible_if' FROM crm.custom_field_def WHERE entity_type = 'company' AND key = $1",
    )
    .bind(key)
    .fetch_all(pool)
    .await
    .unwrap();
    for (found, hidden) in &defs {
        assert_eq!(found, ty, "{key}");
        assert!(!hidden, "{key} must not have visible_if");
    }
    defs.len()
}

#[tokio::test]
async fn hinted_keys_are_never_hidden_and_keep_their_validated_types() {
    let fx = Fx::new().await;
    let hinted: Vec<&str> = companies()
        .fields()
        .iter()
        .filter_map(|f| f.jsonb_key.map(|h| h.key))
        .collect();
    assert_eq!(hinted, HINTED.map(|(k, _)| k));
    for (key, ty) in HINTED {
        assert!(
            check(fx.test.admin(), key, ty).await > 0,
            "{key} has a definition"
        );
    }
}

#[tokio::test]
async fn companies_created_through_the_service_are_found_by_the_hinted_filters() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    for body in [
        json!({"name": "Hollis Freight", "custom": {"existing_customer": true, "use_cases": ["x"], "languages": ["English"]}}),
        json!({"name": "Larkspur Labs", "custom": {"existing_customer": false, "use_cases": ["y"]}}),
        json!({"name": "Quillfeather"}),
    ] {
        fx.service.create_company(&cx, cmd(body)).await.unwrap();
    }
    for (filter, want) in [
        (
            json!({"field": "custom.existing_customer", "op": "eq", "value": true}),
            vec!["Hollis Freight"],
        ),
        (
            json!({"field": "custom.use_cases", "op": "contains_any", "value": ["x"]}),
            vec!["Hollis Freight"],
        ),
        (
            json!({"field": "custom.use_cases", "op": "contains_any", "value": ["x", "y"]}),
            vec!["Hollis Freight", "Larkspur Labs"],
        ),
        (
            json!({"field": "custom.languages", "op": "contains_all", "value": ["English"]}),
            vec!["Hollis Freight"],
        ),
    ] {
        assert_eq!(names(&fx, &filter).await, want, "{filter}");
    }
}

async fn names(fx: &Fx, filter: &Value) -> Vec<String> {
    let request: QueryRequest =
        serde_json::from_value(json!({"filter": filter, "limit": 200})).unwrap();
    let q = companies().validate(&request, user(1)).unwrap();
    let refs = ResolvedRefs::new();
    let cx = fx.cx(member(1));
    let env = QueryEnv::new(cx.principal(), fx.graph.registry(), cx.now(), &refs);
    let mut qb = compile_list(companies(), &q, &env, "c.name").unwrap();
    let mut found: Vec<String> = qb
        .build()
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| r.get::<String, _>("name"))
        .collect();
    found.sort();
    found
}
