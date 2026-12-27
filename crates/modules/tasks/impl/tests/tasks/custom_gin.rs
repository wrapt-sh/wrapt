//! Custom-field filters use the `task_custom` GIN index (db-capacity-reads T4): the opted-in
//! fields, the plans on 30000 rows, and result equality with the old text-extraction predicate.

use std::collections::BTreeSet;

use serde_json::{Value, json};
use sqlx::{Execute, Row};
use uuid::Uuid;
use wrapt_core::query::QueryRequest;
use wrapt_core::time::Clock;
use wrapt_http::query::{QueryEnv, ResolvedRefs, compile_list};
use wrapt_testkit::explain::{assert_plan_lacks, assert_plan_uses_index};

use crate::explain::fields;
use crate::support::{Fx, member, user};

const PROJECT: &str = "01930000-0000-7000-8000-00000000de01";

fn compiled(fx: &Fx, filter: &Value) -> sqlx::QueryBuilder<sqlx::Postgres> {
    let request: QueryRequest =
        serde_json::from_value(json!({"filter": filter, "limit": 200})).unwrap();
    let q = fields::fields().validate(&request, user(1)).unwrap();
    let refs = ResolvedRefs::new();
    let p = member(1);
    let env = QueryEnv::new(&p, fx.graph.registry(), fx.clock.now(), &refs);
    compile_list(fields::fields(), &q, &env, "t.id").unwrap()
}

async fn seed(fx: &Fx, rows: &[(i64, Option<Value>)]) {
    for (number, custom) in rows {
        sqlx::query("INSERT INTO tasks.task (id,number,created_by,updated_by,created_via,updated_via,type_key,title,rank,origin_channel,platform_project_id,status,custom) VALUES ($1,$2,$3,$3,'{}','{}','dev','Fictional task',$4,'api',$5::uuid,'todo',COALESCE($6,'{}'::jsonb))")
            .bind(Uuid::now_v7())
            .bind(number)
            .bind(user(1).as_uuid())
            .bind(format!("r{number:06}"))
            .bind(PROJECT)
            .bind(custom)
            .execute(fx.test.admin())
            .await
            .unwrap();
    }
}

/// Numbers (not ids) of the rows an oracle predicate over `tasks.task t` selects.
async fn oracle(fx: &Fx, predicate: &str) -> BTreeSet<i64> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT number FROM tasks.task t WHERE deleted_at IS NULL AND archived_at IS NULL AND ({predicate})"
    )))
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
    .into_iter()
    .collect()
}

async fn numbers(fx: &Fx, filter: &Value) -> BTreeSet<i64> {
    let mut qb = compiled(fx, filter);
    let sql = qb
        .sql()
        .as_str()
        .replacen("SELECT t.id,", "SELECT t.number AS id,", 1);
    let args = qb.build().take_arguments().unwrap().unwrap();
    sqlx::query_with(sqlx::AssertSqlSafe(sql), args)
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| r.get::<i64, _>("id"))
        .collect()
}

#[test]
fn the_opted_in_fields_are_the_validated_selects_and_multi_selects() {
    let hinted: Vec<&str> = fields::fields()
        .fields()
        .iter()
        .filter(|f| f.jsonb_key.is_some())
        .map(|f| f.name)
        .collect();
    assert_eq!(hinted, ["custom.kind", "custom.surface", "custom.repos"]);
    for f in fields::fields()
        .fields()
        .iter()
        .filter(|f| f.jsonb_key.is_some())
    {
        let hint = f.jsonb_key.unwrap();
        assert_eq!(hint.column, "t.custom");
        assert_eq!(format!("custom.{}", hint.key), f.name);
    }
}

#[tokio::test]
async fn custom_filters_are_served_by_the_gin_index_on_30000_rows() {
    let fx = Fx::new().await;
    sqlx::query("INSERT INTO tasks.task (id,number,created_by,updated_by,created_via,updated_via,type_key,title,rank,origin_channel,platform_project_id,status,custom) SELECT gen_random_uuid(), n, $1, $1, '{}', '{}', 'dev', 'Fictional task ' || n, 'r' || lpad(n::text, 6, '0'), 'api', $2::uuid, 'todo', CASE WHEN n % 500 = 0 THEN jsonb_build_object('kind','bug','surface','web','repos',jsonb_build_array('wrapt.example/rare-' || n)) WHEN n % 3 = 0 THEN jsonb_build_object('kind','feature') ELSE '{}'::jsonb END FROM generate_series(1, 30000) AS n")
        .bind(user(1).as_uuid())
        .bind(PROJECT)
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("ANALYZE tasks.task")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let filters = [
        json!({"field": "custom.kind", "op": "eq", "value": "bug"}),
        json!({"field": "custom.kind", "op": "in", "value": ["bug", "spike"]}),
        json!({"field": "custom.surface", "op": "eq", "value": "web"}),
        json!({"field": "custom.surface", "op": "in", "value": ["web", "api"]}),
        json!({"field": "custom.repos", "op": "contains_all", "value": ["wrapt.example/rare-500"]}),
        json!({"field": "custom.repos", "op": "contains_any", "value": ["wrapt.example/rare-500", "wrapt.example/rare-1000"]}),
    ];
    for filter in filters {
        let mut qb = compiled(&fx, &filter);
        let sql = format!("EXPLAIN (COSTS off) {}", qb.sql().as_str());
        let args = qb.build().take_arguments().unwrap().unwrap();
        let mut tx = fx.test.admin().begin().await.unwrap();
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
        assert_plan_uses_index(&plan, "task_custom");
        assert_plan_lacks(&plan, "Seq Scan on task");
    }
    // The old expression cannot use it: the control that the assertion above can fail.
    let mut tx = fx.test.admin().begin().await.unwrap();
    sqlx::raw_sql("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    let old = wrapt_testkit::explain::explain(
        &mut tx,
        "SELECT t.id FROM tasks.task t WHERE t.custom->>'kind' = 'bug'",
    )
    .await;
    assert_plan_lacks(&old, "task_custom");
}

#[tokio::test]
async fn the_new_predicates_return_what_the_old_ones_did() {
    let fx = Fx::new().await;
    let rows: Vec<(i64, Option<Value>)> = vec![
        (1, None),
        (2, Some(json!({"kind": "bug"}))),
        (3, Some(json!({"kind": null}))),
        (4, Some(json!({"kind": 5, "surface": true}))),
        (5, Some(json!({"kind": "feature", "surface": "web"}))),
        (6, Some(json!({"kind": ["bug"], "surface": {"a": "web"}}))),
        (7, Some(json!({"kind": "BUG", "surface": "api"}))),
        (8, Some(json!({"repos": null}))),
        (9, Some(json!({"repos": []}))),
        (10, Some(json!({"repos": ["a", "b"]}))),
        (11, Some(json!({"repos": ["a"], "kind": "bug"}))),
        (12, Some(json!({"repos": ["B", "c"]}))),
        (13, Some(json!({"repos": [["a"]]}))),
    ];
    seed(&fx, &rows).await;
    let kind = "t.custom->>'kind'";
    let surface = "t.custom->>'surface'";
    let repos = "ARRAY(SELECT jsonb_array_elements_text(COALESCE(NULLIF(t.custom->'repos', 'null'::jsonb), '[]'::jsonb)))";
    let cases: Vec<(Value, String)> = vec![
        (
            json!({"field": "custom.kind", "op": "eq", "value": "bug"}),
            format!("{kind} = 'bug'"),
        ),
        (
            json!({"field": "custom.kind", "op": "eq", "value": "feature"}),
            format!("{kind} = 'feature'"),
        ),
        (
            json!({"field": "custom.kind", "op": "in", "value": ["bug", "feature", "spike"]}),
            format!("{kind} = ANY(ARRAY['bug','feature','spike'])"),
        ),
        (
            json!({"field": "custom.surface", "op": "eq", "value": "web"}),
            format!("{surface} = 'web'"),
        ),
        (
            json!({"field": "custom.surface", "op": "in", "value": ["web", "api"]}),
            format!("{surface} = ANY(ARRAY['web','api'])"),
        ),
        (
            json!({"field": "custom.repos", "op": "contains_any", "value": ["a", "c"]}),
            format!("{repos} && ARRAY['a','c']"),
        ),
        (
            json!({"field": "custom.repos", "op": "contains_any", "value": ["zzz"]}),
            format!("{repos} && ARRAY['zzz']"),
        ),
        (
            json!({"field": "custom.repos", "op": "contains_all", "value": ["a", "b"]}),
            format!("{repos} @> ARRAY['a','b']"),
        ),
        (
            json!({"field": "custom.repos", "op": "contains_all", "value": ["a"]}),
            format!("{repos} @> ARRAY['a']"),
        ),
    ];
    for (filter, old) in cases {
        let expected = oracle(&fx, &old).await;
        assert!(
            !expected.is_empty() || filter["value"] == json!(["zzz"]),
            "{filter}: the oracle matched nothing"
        );
        assert_eq!(numbers(&fx, &filter).await, expected, "{filter}");
    }
    // Rows that must never match: missing key, JSON null, wrong type.
    let bug = numbers(
        &fx,
        &json!({"field": "custom.kind", "op": "eq", "value": "bug"}),
    )
    .await;
    assert_eq!(bug, BTreeSet::from([2, 11]));
}

/// Hinted keys are only safe while every stored value is validated, and validation skips a field
/// hidden by `visible_if` (wrapt_core::fields::validate). The definitions are data, so this guards
/// the shipped seeds: no hinted key has `visible_if`, and each is the validated type the hint
/// assumes. It passes on the shipped migrations; it fails when a definition changes.
#[tokio::test]
async fn hinted_keys_are_never_hidden_and_keep_their_validated_types() {
    let fx = Fx::new().await;
    let expected = [
        ("kind", "select"),
        ("surface", "select"),
        ("repos", "multi_select"),
    ];
    let hinted: Vec<&str> = fields::fields()
        .fields()
        .iter()
        .filter_map(|f| f.jsonb_key.map(|h| h.key))
        .collect();
    assert_eq!(hinted, expected.map(|(k, _)| k));
    for (key, ty) in expected {
        let defs: Vec<(String, bool)> = sqlx::query_as(
            "SELECT type, options ? 'visible_if' FROM tasks.custom_field_def WHERE entity_type = 'task' AND key = $1",
        )
        .bind(key)
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
        assert!(!defs.is_empty(), "{key} has a definition");
        for (found, hidden) in defs {
            assert_eq!(found, ty, "{key}");
            assert!(!hidden, "{key} must not have visible_if");
        }
    }
}

#[tokio::test]
async fn tasks_created_through_the_service_are_found_by_the_hinted_filters() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut made = Vec::new();
    for body in [
        json!({"title": "Fictional bug", "type": "dev", "custom": {"kind": "bug", "repos": ["wrapt.example/a", "wrapt.example/b"]}}),
        json!({"title": "Fictional experiment", "type": "ab", "custom": {"surface": "web"}}),
        json!({"title": "Fictional chore", "type": "dev", "custom": {"kind": "chore"}}),
    ] {
        let task = fx
            .service
            .create(&cx, serde_json::from_value(body).unwrap())
            .await
            .unwrap();
        made.push(task.key.rsplit('-').next().unwrap().parse::<i64>().unwrap());
    }
    let set = |n: &[i64]| n.iter().copied().collect::<BTreeSet<_>>();
    for (filter, want) in [
        (
            json!({"field": "custom.kind", "op": "eq", "value": "bug"}),
            set(&[made[0]]),
        ),
        (
            json!({"field": "custom.kind", "op": "in", "value": ["bug", "chore"]}),
            set(&[made[0], made[2]]),
        ),
        (
            json!({"field": "custom.surface", "op": "eq", "value": "web"}),
            set(&[made[1]]),
        ),
        (
            json!({"field": "custom.repos", "op": "contains_any", "value": ["wrapt.example/b", "x"]}),
            set(&[made[0]]),
        ),
        (
            json!({"field": "custom.repos", "op": "contains_all", "value": ["wrapt.example/a", "wrapt.example/b"]}),
            set(&[made[0]]),
        ),
    ] {
        assert_eq!(numbers(&fx, &filter).await, want, "{filter}");
    }
}
