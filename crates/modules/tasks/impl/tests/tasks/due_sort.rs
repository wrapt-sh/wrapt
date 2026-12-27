//! `ORDER BY due_date` reads `task_due_idx` (performance plan PF-26): the due-date view walks the
//! index in order instead of sorting the table.
use crate::explain::fields;
use crate::explain::query_defaults::{self, Options};
use crate::support::{Fx, member, user};
use serde_json::json;
use sqlx::{Execute, Postgres, QueryBuilder, Row};
use uuid::Uuid;
use wrapt_core::time::Clock;
use wrapt_db::Tx;
use wrapt_http::query::{QueryEnv, ResolvedRefs, compile_list};
use wrapt_testkit::explain::{assert_plan_lacks, assert_plan_uses_index};

/// `n` open tasks; three quarters have a due date spread over 400 days.
async fn seed(n: usize) -> Fx {
    let fx = Fx::new().await;
    fx.clock.set("2026-10-24T12:00:00Z".parse().unwrap());
    let ids: Vec<Uuid> = (0..n).map(|_| Uuid::now_v7()).collect();
    sqlx::query("INSERT INTO tasks.task (id,number,origin_channel,type_key,title,description_md,status,priority,rank,due_date,custom,visibility,acl_principals,created_by,updated_by,created_via,updated_via,created_at,updated_at,platform_project_id) SELECT id,n,'api','dev','Fictional task '||n,'Fictional description','todo',(n%5)::smallint,'a'||lpad(n::text,8,'0')||'V',CASE WHEN n%4<>0 THEN date '2026-01-01'+(n%400)::int END,'{}'::jsonb,'org','{}'::uuid[],$3,$3,$4::jsonb,$4::jsonb,$2,$2,'01930000-0000-7000-8000-00000000de01'::uuid FROM unnest($1::uuid[]) WITH ORDINALITY AS rows(id,n)")
        .bind(&ids).bind(fx.clock.now()).bind(user(1).as_uuid()).bind(json!({"type":"user","user_id":user(1)}))
        .execute(fx.test.admin()).await.unwrap();
    sqlx::raw_sql("ANALYZE tasks.task")
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx
}

fn compiled(fx: &Fx) -> QueryBuilder<Postgres> {
    // The due-date list: tasks due before a date, soonest first.
    let input = serde_json::from_value(json!({
        "filter": {"field": "due", "op": "lt", "value": "2026-11-01"},
        "sort": [{"field": "due", "dir": "asc"}],
        "limit": 50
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

#[tokio::test]
async fn the_due_date_sort_walks_the_due_index() {
    let fx = seed(3000).await;
    let mut tx = fx.tx().await;
    let plan = plan(&mut tx, compiled(&fx)).await;
    assert_plan_uses_index(&plan, "task_due_idx");
    assert_plan_lacks(&plan, "Sort");
}
