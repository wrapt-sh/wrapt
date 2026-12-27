//! Company custom-field filters use the `company_custom` GIN index (db-capacity-reads T4): the
//! opted-in fields, the plans on 30000 rows with sequential scans off, and result equality with
//! the old text-extraction predicate. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use serde_json::{Value, json};
use sqlx::{Execute, PgPool, Row};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::query::QueryRequest;
use wrapt_crm::plan_testing::companies;
use wrapt_graph::GraphRegistry;
use wrapt_http::query::{QueryEnv, ResolvedRefs, compile_list};
use wrapt_testkit::TestDb;
use wrapt_testkit::explain::{assert_plan_lacks, assert_plan_uses_index};

/// The seeded system user, so `created_by` has a row to point at.
const SYSTEM: Uuid = Uuid::from_u128(0x0000_0000_0000_7000_8000_0000_0000_0001);
const PROJECT: &str = "01930000-0000-7000-8000-00000000de01";

fn user() -> UserId {
    UserId::from_uuid(Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0001))
}

/// Compiles `filter` against the company registry; the select list is the company number.
fn compiled(filter: &Value) -> sqlx::QueryBuilder<sqlx::Postgres> {
    let request: QueryRequest =
        serde_json::from_value(json!({"filter": filter, "limit": 200})).unwrap();
    let q = companies().validate(&request, user()).unwrap();
    let refs = ResolvedRefs::new();
    let principal = Principal::new(user(), Role::Member, PrincipalKind::Session);
    let graph = GraphRegistry::builder().build().unwrap();
    let now = "2026-10-22T12:00:00Z".parse().unwrap();
    let env = QueryEnv::new(&principal, &graph, now, &refs);
    compile_list(companies(), &q, &env, "c.number").unwrap()
}

async fn seed(pool: &PgPool, rows: &[(i64, Option<Value>)]) {
    let via = json!({"type": "user", "user_id": SYSTEM});
    for (number, custom) in rows {
        sqlx::query("INSERT INTO crm.company (id, number, name, origin, created_by, updated_by, created_via, updated_via, project_id, custom) VALUES ($1, $2, $3, 'manual', $4, $4, $5, $5, $6::uuid, COALESCE($7, '{}'::jsonb))")
            .bind(Uuid::now_v7())
            .bind(number)
            .bind(format!("Fictional Co {number}"))
            .bind(SYSTEM)
            .bind(&via)
            .bind(PROJECT)
            .bind(custom)
            .execute(pool)
            .await
            .unwrap();
    }
}

async fn numbers(pool: &PgPool, filter: &Value) -> BTreeSet<i64> {
    let mut qb = compiled(filter);
    let args = qb.build().take_arguments().unwrap().unwrap();
    let sql = qb.sql().as_str().to_owned();
    sqlx::query_with(sqlx::AssertSqlSafe(sql), args)
        .fetch_all(pool)
        .await
        .unwrap()
        .iter()
        .map(|r| r.get::<i64, _>("number"))
        .collect()
}

/// Company numbers an oracle predicate over `crm.company c` selects.
async fn oracle(pool: &PgPool, predicate: &str) -> BTreeSet<i64> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT number FROM crm.company c WHERE deleted_at IS NULL AND archived_at IS NULL AND ({predicate})"
    )))
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .collect()
}

fn list(key: &str) -> String {
    format!(
        "ARRAY(SELECT jsonb_array_elements_text(CASE WHEN jsonb_typeof(c.custom->'{key}') = 'array' THEN c.custom->'{key}' ELSE '[]'::jsonb END))"
    )
}

#[test]
fn the_opted_in_fields_are_the_validated_multi_selects_and_the_customer_checkbox() {
    let hinted: Vec<&str> = companies()
        .fields()
        .iter()
        .filter(|f| f.jsonb_key.is_some())
        .map(|f| f.name)
        .collect();
    assert_eq!(
        hinted,
        [
            "custom.use_cases",
            "custom.industry",
            "custom.regions",
            "custom.languages",
            "custom.existing_customer"
        ]
    );
    for f in companies()
        .fields()
        .iter()
        .filter(|f| f.jsonb_key.is_some())
    {
        let hint = f.jsonb_key.unwrap();
        assert_eq!(hint.column, "c.custom");
        assert_eq!(format!("custom.{}", hint.key), f.name);
    }
    // Hidden or unvalidated: the old expression stays.
    assert!(
        companies()
            .field("custom.support_channels")
            .unwrap()
            .jsonb_key
            .is_none()
    );
}

#[tokio::test]
async fn company_custom_filters_are_served_by_the_gin_index_on_30000_rows() {
    let test = TestDb::new().await.unwrap();
    let via = json!({"type": "user", "user_id": SYSTEM});
    sqlx::query("INSERT INTO crm.company (id, number, name, origin, created_by, updated_by, created_via, updated_via, project_id, custom) SELECT md5('company-' || g)::uuid, 10000 + g, 'Fictional Co ' || g, 'manual', $1, $1, $2, $2, $3::uuid, CASE WHEN g % 500 = 0 THEN jsonb_build_object('use_cases', jsonb_build_array('Rare ' || g), 'industry', jsonb_build_array('Rare ' || g), 'regions', jsonb_build_array('Rare ' || g), 'languages', jsonb_build_array('Rare ' || g), 'existing_customer', true) WHEN g % 3 = 0 THEN jsonb_build_object('existing_customer', false) ELSE '{}'::jsonb END FROM generate_series(1, 30000) g")
        .bind(SYSTEM)
        .bind(&via)
        .bind(PROJECT)
        .execute(test.admin())
        .await
        .unwrap();
    sqlx::query("ANALYZE crm.company")
        .execute(test.admin())
        .await
        .unwrap();
    let mut filters = vec![json!({"field": "custom.existing_customer", "op": "eq", "value": true})];
    for field in ["use_cases", "industry", "regions", "languages"] {
        let name = format!("custom.{field}");
        filters
            .push(json!({"field": name, "op": "contains_any", "value": ["Rare 500", "Rare 1000"]}));
        filters.push(json!({"field": name, "op": "contains_all", "value": ["Rare 500"]}));
    }
    for filter in filters {
        let mut qb = compiled(&filter);
        let sql = format!("EXPLAIN (COSTS off) {}", qb.sql().as_str());
        let args = qb.build().take_arguments().unwrap().unwrap();
        let mut tx = test.admin().begin().await.unwrap();
        sqlx::raw_sql("SET LOCAL enable_seqscan = off")
            .execute(&mut *tx)
            .await
            .unwrap();
        let plan = sqlx::query_with(sqlx::AssertSqlSafe(sql), args)
            .fetch_all(&mut *tx)
            .await
            .unwrap()
            .iter()
            .map(|r| r.get::<String, _>(0))
            .collect::<Vec<_>>()
            .join("\n");
        assert_plan_uses_index(&plan, "company_custom");
        assert_plan_lacks(&plan, "Seq Scan on company");
    }
    // The old expression cannot use it: the control that the assertions above can fail.
    let mut tx = test.admin().begin().await.unwrap();
    sqlx::raw_sql("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    let old = wrapt_testkit::explain::explain(
        &mut tx,
        "SELECT c.number FROM crm.company c WHERE c.custom->>'existing_customer' = 'true'",
    )
    .await;
    assert_plan_lacks(&old, "company_custom");
}

#[tokio::test]
async fn the_new_predicates_return_what_the_old_ones_did() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    let rows: Vec<(i64, Option<Value>)> = vec![
        (1, None),
        (2, Some(json!({"use_cases": ["Operations", "Marketing"]}))),
        (3, Some(json!({"use_cases": null}))),
        (4, Some(json!({"use_cases": "Operations"}))),
        (
            5,
            Some(json!({"use_cases": ["Operations"], "industry": ["Retail"]})),
        ),
        (6, Some(json!({"use_cases": []}))),
        (
            7,
            Some(json!({"use_cases": [["Operations"]], "languages": ["English", "German"]})),
        ),
        (
            8,
            Some(json!({"regions": ["North America"], "languages": ["English"]})),
        ),
        (9, Some(json!({"use_cases": ["operations"]}))),
        (10, Some(json!({"existing_customer": true}))),
        (11, Some(json!({"existing_customer": false}))),
        (12, Some(json!({"existing_customer": null}))),
        (13, Some(json!({"existing_customer": "yes"}))),
        (14, Some(json!({"existing_customer": 1}))),
        (15, Some(json!({"existing_customer": "false"}))),
        (16, Some(json!({"existing_customer": ["true"]}))),
        (17, Some(json!({"existing_customer": "true"}))),
        (18, Some(json!({"existing_customer": "True"}))),
    ];
    seed(pool, &rows).await;
    let mut cases: Vec<(Value, String)> = Vec::new();
    for key in ["use_cases", "industry", "regions", "languages"] {
        let name = format!("custom.{key}");
        let expr = list(key);
        for values in [
            vec!["Operations"],
            vec!["Operations", "Marketing"],
            vec!["Retail", "North America", "English"],
            vec!["nothing"],
        ] {
            let array = format!(
                "ARRAY[{}]",
                values
                    .iter()
                    .map(|v| format!("'{v}'"))
                    .collect::<Vec<_>>()
                    .join(",")
            );
            cases.push((
                json!({"field": name, "op": "contains_any", "value": values}),
                format!("{expr} && {array}"),
            ));
            cases.push((
                json!({"field": name, "op": "contains_all", "value": values}),
                format!("{expr} @> {array}"),
            ));
        }
    }
    cases.push((
        json!({"field": "custom.existing_customer", "op": "eq", "value": true}),
        "COALESCE(c.custom->>'existing_customer' = 'true', false) = true".to_owned(),
    ));
    for (filter, old) in cases {
        let expected = oracle(pool, &old).await;
        assert_eq!(numbers(pool, &filter).await, expected, "{filter}");
    }
    // Spot checks that the seeded shapes matter: missing key, JSON null, a wrong type and a
    // match each behave as before.
    let codex = numbers(
        pool,
        &json!({"field": "custom.use_cases", "op": "contains_any", "value": ["Operations"]}),
    )
    .await;
    assert_eq!(codex, BTreeSet::from([2, 5]));
    let customers = numbers(
        pool,
        &json!({"field": "custom.existing_customer", "op": "eq", "value": true}),
    )
    .await;
    assert_eq!(customers, BTreeSet::from([10, 17]));
}

/// Imported legacy rows may hold the string `"true"`; the old expression (`->>'k' = 'true'`)
/// matched it and so does the containment (a `{"k": "true"}` term OR-ed with `{"k": true}`).
#[tokio::test]
async fn a_string_true_is_found_like_a_json_true() {
    let test = TestDb::new().await.unwrap();
    seed(
        test.admin(),
        &[
            (1, Some(json!({"existing_customer": "true"}))),
            (2, Some(json!({"existing_customer": true}))),
            (3, Some(json!({"existing_customer": false}))),
            (4, Some(json!({"existing_customer": "false"}))),
            (5, Some(json!({"existing_customer": "yes"}))),
            (6, Some(json!({"existing_customer": null}))),
            (7, Some(json!({"other": true}))),
            (8, None),
        ],
    )
    .await;
    let old = oracle(
        test.admin(),
        "COALESCE(c.custom->>'existing_customer' = 'true', false)",
    )
    .await;
    assert_eq!(old, BTreeSet::from([1, 2]));
    let new = numbers(
        test.admin(),
        &json!({"field": "custom.existing_customer", "op": "eq", "value": true}),
    )
    .await;
    assert_eq!(new, BTreeSet::from([1, 2]));
}

/// `support_channels` is hidden unless `use_cases` has Support, and a hidden value is stored
/// unvalidated, so `[1]` is accepted: text extraction matches it, containment would not.
#[tokio::test]
async fn support_channels_keeps_text_extraction_for_unvalidated_numbers() {
    let test = TestDb::new().await.unwrap();
    seed(
        test.admin(),
        &[
            (
                1,
                Some(json!({"use_cases": ["Operations"], "support_channels": [1]})),
            ),
            (2, Some(json!({"support_channels": ["Email"]}))),
            (3, None),
        ],
    )
    .await;
    let any = numbers(
        test.admin(),
        &json!({"field": "custom.support_channels", "op": "contains_any", "value": ["1"]}),
    )
    .await;
    assert_eq!(any, BTreeSet::from([1]));
    let all = numbers(
        test.admin(),
        &json!({"field": "custom.support_channels", "op": "contains_all", "value": ["1"]}),
    )
    .await;
    assert_eq!(all, BTreeSet::from([1]));
}
