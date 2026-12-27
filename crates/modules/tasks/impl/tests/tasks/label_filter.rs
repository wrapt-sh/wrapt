//! The `labels` filter compiles to `EXISTS` probes (performance plan PF-03): the plan starts from
//! `task_label_label` instead of a correlated subselect per task, and the exact-name semantics of
//! the old `ARRAY(..) &&` expression are kept.
use crate::explain::fields;
use crate::explain::query_defaults::{self, Options};
use crate::support::{Fx, member, user};
use serde_json::json;
use sqlx::{Execute, Postgres, QueryBuilder, Row};
use std::collections::BTreeSet;
use uuid::Uuid;
use wrapt_core::time::Clock;
use wrapt_db::Tx;
use wrapt_http::query::{QueryEnv, ResolvedRefs, compile_list};
use wrapt_testkit::explain::{assert_plan_lacks, assert_plan_uses_index};

const OLD_LABELS: &str = "ARRAY(SELECT l.name FROM tasks.task_label tl JOIN tasks.label l ON l.id = tl.label_id WHERE tl.task_id = t.id)";

/// `n` open tasks; three named labels (`Bug`, `bug-fix`, `Accessibility`) on disjoint slices of
/// them, and 200 filler labels so the planner has a real choice.
async fn seed(n: usize) -> Fx {
    let fx = Fx::new().await;
    fx.clock.set("2026-10-24T12:00:00Z".parse().unwrap());
    let ids: Vec<Uuid> = (0..n).map(|_| Uuid::now_v7()).collect();
    sqlx::query("INSERT INTO tasks.task (id,number,origin_channel,type_key,title,description_md,status,priority,rank,custom,visibility,acl_principals,created_by,updated_by,created_via,updated_via,created_at,updated_at,platform_project_id) SELECT id,n,'api','dev','Fictional task '||n,'Fictional description','todo',(n%5)::smallint,'a'||lpad(n::text,8,'0')||'V','{}'::jsonb,'org','{}'::uuid[],$3,$3,$4::jsonb,$4::jsonb,$2,$2,'01930000-0000-7000-8000-00000000de01'::uuid FROM unnest($1::uuid[]) WITH ORDINALITY AS rows(id,n)")
        .bind(&ids).bind(fx.clock.now()).bind(user(1).as_uuid()).bind(json!({"type":"user","user_id":user(1)}))
        .execute(fx.test.admin()).await.unwrap();
    sqlx::query("INSERT INTO tasks.label (id,name,color,created_by,project_id) SELECT md5('label-'||g)::uuid, CASE g WHEN 0 THEN 'Bug' WHEN 1 THEN 'bug-fix' WHEN 2 THEN 'Accessibility' ELSE 'filler-'||g END,'#6B7280',$1,'01930000-0000-7000-8000-00000000de01'::uuid FROM generate_series(0,202) g")
        .bind(user(1).as_uuid()).execute(fx.test.admin()).await.unwrap();
    // Bug on n%20=0, bug-fix on n%20 in (0,1), Accessibility on n%50=7; filler on the rest.
    sqlx::query("INSERT INTO tasks.task_label (task_id,label_id) SELECT t.id, l.id FROM tasks.task t JOIN tasks.label l ON (l.name='Bug' AND t.number%20=0) OR (l.name='bug-fix' AND t.number%20 IN (0,1)) OR (l.name='Accessibility' AND t.number%50=7) OR (l.name='filler-'||(3+t.number%200) AND t.number%3=0)")
        .execute(fx.test.admin()).await.unwrap();
    sqlx::raw_sql("ANALYZE tasks.task; ANALYZE tasks.label; ANALYZE tasks.task_label")
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx
}

fn compiled(fx: &Fx, op: &str, values: &[&str]) -> QueryBuilder<Postgres> {
    let input = serde_json::from_value(json!({
        "filter": {"field": "labels", "op": op, "value": values},
        "limit": 200
    }))
    .unwrap();
    let (request, base) = query_defaults::apply(input, &Options::default()).unwrap();
    let p = member(1);
    let q = fields::fields()
        .validate_with(&request, base.as_ref(), user(1))
        .unwrap();
    let refs = ResolvedRefs::new();
    let zone = jiff::tz::TimeZone::UTC;
    let env = QueryEnv::new(&p, fx.graph.registry(), fx.clock.now(), &refs).with_zone(&zone);
    compile_list(fields::fields(), &q, &env, fields::SUMMARY_COLUMNS).unwrap()
}

async fn plan(tx: &mut Tx, mut qb: QueryBuilder<Postgres>) -> String {
    let sql = format!("EXPLAIN (COSTS off) {}", qb.sql().as_str());
    let args = qb.build().take_arguments().unwrap().unwrap();
    sqlx::query_with(sqlx::AssertSqlSafe(sql), args)
        .fetch_all(&mut **tx)
        .await
        .unwrap()
        .iter()
        .map(|r| r.get::<String, _>(0))
        .collect::<Vec<_>>()
        .join("\n")
}

async fn new_ids(fx: &Fx, op: &str, values: &[&str]) -> BTreeSet<Uuid> {
    let mut qb = compiled(fx, op, values);
    let mut tx = fx.tx().await;
    qb.build()
        .fetch_all(&mut *tx)
        .await
        .unwrap()
        .iter()
        .map(|r| r.get::<Uuid, _>("id"))
        .collect()
}

/// The pre-PF1 statement: the opaque array expression with `&&`, `@>` or `NOT (.. && ..)`.
async fn old_ids(fx: &Fx, op: &str, values: &[&str]) -> BTreeSet<Uuid> {
    let predicate = match op {
        "contains_any" => format!("{OLD_LABELS} && $1::text[]"),
        "contains_all" => format!("{OLD_LABELS} @> $1::text[]"),
        _ => format!("NOT (coalesce({OLD_LABELS}, '{{}}') && $1::text[])"),
    };
    let values: Vec<String> = values.iter().map(|v| (*v).to_owned()).collect();
    let sql = format!(
        "SELECT t.id FROM tasks.task t WHERE t.deleted_at IS NULL AND t.archived_at IS NULL AND {predicate}"
    );
    let mut tx = fx.tx().await;
    sqlx::query_scalar::<_, Uuid>(sqlx::AssertSqlSafe(sql))
        .bind(values)
        .fetch_all(&mut *tx)
        .await
        .unwrap()
        .into_iter()
        .collect()
}

#[tokio::test]
async fn the_label_filter_starts_from_the_label_index() {
    let fx = seed(2000).await;
    for (op, values) in [
        ("contains_all", vec!["Accessibility"]),
        ("contains_any", vec!["Accessibility", "Bug"]),
        ("contains_none", vec!["Accessibility"]),
    ] {
        let mut tx = fx.tx().await;
        let plan = plan(&mut tx, compiled(&fx, op, &values)).await;
        if op != "contains_none" {
            assert_plan_uses_index(&plan, "task_label_label");
        }
        assert_plan_lacks(&plan, "SubPlan");
    }
}

#[tokio::test]
async fn the_exists_rewrite_returns_what_the_array_expression_returned() {
    let fx = seed(150).await;
    let cases: &[(&str, &[&str])] = &[
        ("contains_any", &["Bug"]),
        ("contains_any", &["bug"]),
        ("contains_any", &["BUG"]),
        ("contains_any", &["bug-fix", "Accessibility"]),
        ("contains_any", &["Bug", "nope"]),
        ("contains_any", &["nope"]),
        ("contains_all", &["Bug"]),
        ("contains_all", &["bug"]),
        ("contains_all", &["Bug", "bug-fix"]),
        ("contains_all", &["bug-fix", "Accessibility"]),
        ("contains_all", &["nope"]),
        ("contains_none", &["Bug"]),
        ("contains_none", &["bug"]),
        ("contains_none", &["Bug", "Accessibility"]),
        ("contains_none", &["nope"]),
    ];
    for (op, values) in cases {
        let old = old_ids(&fx, op, values).await;
        assert_eq!(new_ids(&fx, op, values).await, old, "{op} {values:?}");
    }
    // the cases are not vacuous: `Bug` matches exactly, `bug` and `BUG` match nothing
    assert!(!old_ids(&fx, "contains_any", &["Bug"]).await.is_empty());
    assert!(old_ids(&fx, "contains_any", &["bug"]).await.is_empty());
    assert!(old_ids(&fx, "contains_any", &["BUG"]).await.is_empty());
}
