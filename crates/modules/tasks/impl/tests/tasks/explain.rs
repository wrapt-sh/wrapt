//! Normal-planner EXPLAIN gate.
// Compile the actual registry, view definitions and defaults, including their pure AST tests.
// Keeping these modules private avoids exporting implementation hooks from wrapt-tasks.
#[path = "../../src/fields.rs"]
pub(crate) mod fields;
#[path = "../../src/query_defaults.rs"]
pub(crate) mod query_defaults;
#[path = "../../src/views.rs"]
pub(crate) mod views;

use crate::support::{Fx, member, user};
use query_defaults::Options;
use serde_json::json;
use sqlx::{Execute, Postgres, QueryBuilder, Row};
use uuid::Uuid;
use wrapt_core::{principal::Role, time::Clock};
use wrapt_db::Tx;
use wrapt_http::query::{QueryEnv, ResolvedRefs, compile_groups, compile_list};
use wrapt_identity::SeedUser;

/// Direct inserts keep the gate independent of service write cost. Twenty percent open,
/// 300 recent closures at 5k, older closures, 10% archived, 5% restricted, six types,
/// ten assignees, nullable assignments, labels, subscriptions and readable blockers.
async fn fixture(n: usize) -> Fx {
    let fx = Fx::new().await;
    fx.clock.set("2026-10-24T12:00:00Z".parse().unwrap());
    fx.deps
        .identity
        .seed_users(&[SeedUser {
            id: user(10),
            email: "user10@wrapt.example",
            handle: "@user10",
            display_name: "Fictional assignee",
            role: Role::Member,
        }])
        .await
        .unwrap();
    let ids: Vec<Uuid> = (0..n).map(|_| Uuid::now_v7()).collect();
    let users: Vec<Uuid> = (1..=10).map(|n| user(n).as_uuid()).collect();
    sqlx::query("WITH fixture AS (SELECT id,n,n%100 AS bucket,CASE WHEN n%100<20 THEN (ARRAY['backlog','todo','in_progress','in_review'])[1+(n%4)::int] WHEN n%100<22 THEN 'suggested' WHEN n%2=0 THEN 'done' ELSE 'canceled' END AS status FROM unnest($1::uuid[]) WITH ORDINALITY AS rows(id,n)) INSERT INTO tasks.task (id,number,origin_channel,type_key,title,description_md,status,priority,assignee_id,rank,due_date,custom,visibility,acl_principals,created_by,updated_by,created_via,updated_via,created_at,updated_at,completed_at,canceled_at,cancel_reason,archived_at,platform_project_id) SELECT id,n,'api',(ARRAY['dev','ab','sales','mkt','infra','harness'])[1+(n%6)::int],'Fictional task '||n,'Fictional description',status,(n%5)::smallint,CASE WHEN n%11<>0 THEN ($3::uuid[])[1+(n%10)::int] END,'a'||lpad(n::text,8,'0')||'V',($2::timestamptz AT TIME ZONE 'UTC')::date-(n%10)::int,CASE WHEN n%6=0 THEN '{\"kind\":\"bug\",\"repos\":[\"wrapt.example/backend\"]}'::jsonb ELSE '{}'::jsonb END,CASE WHEN n%20=0 THEN 'restricted' ELSE 'org' END,CASE WHEN n%20=0 THEN ARRAY[($3::uuid[])[2]] ELSE '{}'::uuid[] END,($3::uuid[])[1+(n%2)::int],($3::uuid[])[1],$4::jsonb,$4::jsonb,$2,$2,CASE WHEN status='done' THEN $2::timestamptz - CASE WHEN bucket BETWEEN 22 AND 27 THEN interval '2 days' ELSE interval '100 days' END END,CASE WHEN status='canceled' THEN $2::timestamptz - CASE WHEN bucket BETWEEN 22 AND 27 THEN interval '2 days' ELSE interval '100 days' END END,CASE WHEN status='canceled' THEN 'obsolete' END,CASE WHEN bucket>=90 THEN $2::timestamptz - interval '30 days' END,'01930000-0000-7000-8000-00000000de01'::uuid FROM fixture")
        .bind(&ids).bind(fx.clock.now()).bind(&users).bind(json!({"type":"user","user_id":user(1)})).execute(fx.test.admin()).await.unwrap();
    let labels: Vec<Uuid> = (0..200).map(|_| Uuid::now_v7()).collect();
    sqlx::query("INSERT INTO tasks.label (id,name,color,created_by,project_id) SELECT id,'fixture-'||(n-1),'#6B7280',$2,'01930000-0000-7000-8000-00000000de01'::uuid FROM unnest($1::uuid[]) WITH ORDINALITY AS rows(id,n)")
        .bind(labels).bind(user(1).as_uuid()).execute(fx.test.admin()).await.unwrap();
    sqlx::query("INSERT INTO tasks.task_label (task_id,label_id) SELECT t.id,l.id FROM tasks.task t JOIN tasks.label l ON l.name='fixture-'||(t.number%200)").execute(fx.test.admin()).await.unwrap();
    sqlx::query("INSERT INTO tasks.subscription (task_id,user_id,reason) SELECT id,$1,'manual' FROM tasks.task WHERE number%5=0").bind(user(1).as_uuid()).execute(fx.test.admin()).await.unwrap();
    sqlx::query("INSERT INTO tasks.relation (id,kind,from_id,to_id,created_by) SELECT md5('fixture-relation-'||t.number)::uuid,'blocks',b.id,t.id,$1 FROM tasks.task t JOIN tasks.task b ON b.number=1 WHERE t.number%100=2").bind(user(1).as_uuid()).execute(fx.test.admin()).await.unwrap();
    // Table statistics, including the small relation table, are deliberate fixture inputs.
    sqlx::raw_sql("ANALYZE tasks.task; ANALYZE tasks.subscription; ANALYZE tasks.relation; ANALYZE tasks.label; ANALYZE tasks.task_label").execute(fx.test.admin()).await.unwrap();
    fx
}
struct Case {
    name: String,
    view: Option<String>,
    group: Option<&'static str>,
}

fn compiled(fx: &Fx, case: &Case) -> QueryBuilder<Postgres> {
    let input =
        serde_json::from_value(json!({"group_by":case.group.map(|field| json!({"field":field}))}))
            .unwrap();
    let (request, base) = query_defaults::apply(
        input,
        &Options {
            view: case.view.clone(),
            ..Options::default()
        },
    )
    .unwrap();
    let p = member(1);
    let q = fields::fields()
        .validate_with(&request, base.as_ref(), user(1))
        .unwrap();
    let refs = ResolvedRefs::new();
    let zone = jiff::tz::TimeZone::get("Pacific/Kiritimati").unwrap();
    let env = QueryEnv::new(&p, fx.graph.registry(), fx.clock.now(), &refs).with_zone(&zone);
    if case.group.is_some() {
        compile_groups(fields::fields(), &q, &env, fields::SUMMARY_COLUMNS).unwrap()
    } else {
        compile_list(fields::fields(), &q, &env, fields::SUMMARY_COLUMNS).unwrap()
    }
}
async fn explain(tx: &mut Tx, mut qb: QueryBuilder<Postgres>) -> Vec<String> {
    let sql = format!("EXPLAIN {}", qb.sql().as_str());
    let args = qb.build().take_arguments().unwrap().unwrap();
    sqlx::query_with(sqlx::AssertSqlSafe(sql), args)
        .fetch_all(&mut **tx)
        .await
        .unwrap()
        .iter()
        .map(|r| r.get::<String, _>(0))
        .collect()
}
fn cases() -> Vec<Case> {
    let views = views::built_ins();
    assert_eq!(views.len(), 12);
    std::iter::once(Case {
        name: "default".into(),
        view: None,
        group: None,
    })
    .chain(views.into_iter().map(|v| Case {
        name: v.id.clone(),
        view: Some(v.id),
        group: None,
    }))
    .collect()
}
/// Boards as the client opens them (the `all_open` view) grouped by status and by the WK1c group
/// sources. The board's own rows (`task t`) must come from an index. The parent source may hash
/// the readable parents (`task p`): a board reads every matching row for its window functions, so
/// one pass over the parents beats one index probe per row.
fn grouped_cases() -> Vec<Case> {
    ["status", "due", "labels", "parent"]
        .into_iter()
        .map(|field| Case {
            name: format!("grouped {field} (all_open)"),
            view: Some("all_open".into()),
            group: Some(field),
        })
        .collect()
}

#[tokio::test]
async fn built_in_views_avoid_task_sequential_scans_with_the_normal_planner() {
    let fx = fixture(5000).await;
    let mut failures = Vec::new();
    for case in cases() {
        let mut tx = fx.tx().await;
        let plan = explain(&mut tx, compiled(&fx, &case)).await;
        println!("{}:\n{}", case.name, plan.join("\n"));
        if plan.iter().any(|line| line.contains("Seq Scan on task ")) {
            failures.push((case.name, plan));
        }
    }
    for case in grouped_cases() {
        let mut tx = fx.tx().await;
        let plan = explain(&mut tx, compiled(&fx, &case)).await;
        println!("{}:\n{}", case.name, plan.join("\n"));
        if plan.iter().any(|line| line.contains("Seq Scan on task t ")) {
            failures.push((case.name, plan));
        }
    }
    assert!(
        failures.is_empty(),
        "built-in views must use task indexes: {failures:#?}"
    );
}
