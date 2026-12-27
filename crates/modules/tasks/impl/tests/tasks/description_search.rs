//! The list filter's free text (`text`) also matches task descriptions (performance plan PF-32).
//! Results are checked through the real route; the plan test checks `task_description_trgm` is used.
use crate::explain::fields;
use crate::explain::query_defaults::{self, Options};
use crate::support::{Fx, http::Api as App, member, user};
use serde_json::{Value, json};
use sqlx::{Execute, Postgres, QueryBuilder, Row};
use uuid::Uuid;
use wrapt_core::time::Clock;
use wrapt_db::Tx;
use wrapt_http::query::{QueryEnv, ResolvedRefs, compile_list};
use wrapt_tasks_api::{CreateTask, Task};
use wrapt_testkit::explain::assert_plan_uses_index;

const QUERY: &str = "/api/v1/tasks:query";

async fn create(app: &App, input: Value) -> Task {
    let input: CreateTask = serde_json::from_value(input).unwrap();
    app.fx
        .service
        .create(&app.fx.cx(member(1)), input)
        .await
        .unwrap()
}

async fn found(app: &App, text: &str) -> Vec<String> {
    let r = app
        .call(
            "tok-ann",
            "POST",
            QUERY,
            QUERY,
            &[],
            Some(json!({"text": text})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    r.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["key"].as_str().unwrap().into())
        .collect()
}

#[tokio::test]
async fn text_matches_descriptions_titles_and_treats_wildcards_literally() {
    let app = App::new().await;
    let by_description = create(
        &app,
        json!({"title":"Checkout fix","description_md":"The zebrafish importer drops rows."}),
    )
    .await;
    let by_title = create(
        &app,
        json!({"title":"Narwhal rollout","description_md":"Nothing relevant here."}),
    )
    .await;
    let percent = create(
        &app,
        json!({"title":"Discount","description_md":"Give 100% off the plan."}),
    )
    .await;
    let underscore = create(
        &app,
        json!({"title":"Naming","description_md":"Rename snake_case fields."}),
    )
    .await;
    create(
        &app,
        json!({"title":"Other","description_md":"Give 100 percent off, snakeXcase."}),
    )
    .await;

    assert_eq!(
        found(&app, "zebrafish").await,
        std::slice::from_ref(&by_description.key)
    );
    assert_eq!(
        found(&app, "ZEBRAFISH importer").await,
        [by_description.key]
    );
    assert_eq!(found(&app, "narwhal").await, [by_title.key]);
    assert!(found(&app, "quokka").await.is_empty());
    // `%` and `_` are literal: `100%` does not match "100 percent", `snake_case` not "snakeXcase".
    assert_eq!(
        found(&app, "100%").await,
        std::slice::from_ref(&percent.key)
    );
    assert_eq!(
        found(&app, "snake_case").await,
        std::slice::from_ref(&underscore.key)
    );
    assert_eq!(found(&app, "%").await, [percent.key]);
    assert_eq!(found(&app, "_").await, [underscore.key]);
}

/// Several thousand tasks with varied, realistic text; a few carry the rare token.
async fn seed(n: usize) -> Fx {
    let fx = Fx::new().await;
    fx.clock.set("2026-10-24T12:00:00Z".parse().unwrap());
    let ids: Vec<Uuid> = (0..n).map(|_| Uuid::now_v7()).collect();
    sqlx::query("INSERT INTO tasks.task (id,number,origin_channel,type_key,title,description_md,status,priority,rank,custom,visibility,acl_principals,created_by,updated_by,created_via,updated_via,created_at,updated_at,platform_project_id) SELECT id,n,'api','dev','Fictional task '||md5(n::text),(SELECT string_agg(md5((n*31+k)::text),' ') FROM generate_series(1,1+(n%12)::int) k)||CASE WHEN n%1500=0 THEN ' zqxjvkrare' ELSE '' END,'todo',(n%5)::smallint,'a'||lpad(n::text,8,'0')||'V','{}'::jsonb,'org','{}'::uuid[],$3,$3,$4::jsonb,$4::jsonb,$2,$2,'01930000-0000-7000-8000-00000000de01'::uuid FROM unnest($1::uuid[]) WITH ORDINALITY AS rows(id,n)")
        .bind(&ids).bind(fx.clock.now()).bind(user(1).as_uuid()).bind(json!({"type":"user","user_id":user(1)}))
        .execute(fx.test.admin()).await.unwrap();
    // VACUUM, not just ANALYZE: it flushes the GIN pending lists and records the index page counts
    // the planner's GIN cost estimate needs. After a bare ANALYZE it prefers a sequential scan.
    sqlx::raw_sql("VACUUM (ANALYZE) tasks.task")
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx
}

fn compiled(fx: &Fx, text: &str) -> QueryBuilder<Postgres> {
    let input = serde_json::from_value(json!({"text": text, "limit": 50})).unwrap();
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
async fn a_description_term_reads_the_description_trigram_index() {
    let fx = seed(6000).await;
    let mut tx = fx.tx().await;
    let plan = plan(&mut tx, compiled(&fx, "zqxjvkrare")).await;
    assert_plan_uses_index(&plan, "task_description_trgm");
}
