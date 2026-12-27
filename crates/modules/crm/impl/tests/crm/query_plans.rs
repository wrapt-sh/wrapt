//! Plans of the company and person name search and the company default sort (performance plan
//! PF-23): the compiled `ILIKE` over the plain `name` and `full_name` columns uses the plain
//! trigram indexes, and the default sort walks `company_list_name_idx`.

use std::collections::BTreeSet;

use serde_json::{Value, json};
use sqlx::{Execute, Postgres, QueryBuilder, Row};
use uuid::Uuid;
use wrapt_core::query::QueryRequest;
use wrapt_crm::plan_testing::{COMPANY_SELECT, PERSON_SELECT, companies, people};
use wrapt_http::query::{FieldRegistry, QueryEnv, ResolvedRefs, compile_list};
use wrapt_testkit::explain::{assert_plan_lacks, assert_plan_uses_index};

use crate::support::{Fx, member, user};

const N: i64 = 20_000;

/// `N` companies and people with fictional names; every 1000th has a mixed-case rare name.
async fn seed() -> Fx {
    let fx = Fx::new().await;
    let via = json!({"type": "user", "user_id": user(1)});
    sqlx::query(
        "INSERT INTO crm.company (id, number, name, origin, website, created_by, updated_by,
            created_via, updated_via, project_id)
         SELECT md5('company-' || g)::uuid, 10000 + g,
            CASE WHEN g % 1000 = 0 THEN 'ZzQxAcme Rocket ' || g ELSE 'Fictional Co ' || md5(g::text) END,
            'manual', repeat('https://wide.example/', 40), $1, $1, $2, $2, '01930000-0000-7000-8000-00000000de01'::uuid
           FROM generate_series(1, $3) g",
    )
    .bind(user(1).as_uuid())
    .bind(&via)
    .bind(N)
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO crm.person (id, number, full_name, origin, title, created_by, updated_by,
            created_via, updated_via, project_id)
         SELECT md5('person-' || g)::uuid, 10000 + g,
            CASE WHEN g % 1000 = 0 THEN 'ZzQxZhang Wei ' || g ELSE 'Fictional Person ' || md5(g::text) END,
            'manual', repeat('Senior Engineer ', 50), $1, $1, $2, $2, '01930000-0000-7000-8000-00000000de01'::uuid
           FROM generate_series(1, $3) g",
    )
    .bind(user(1).as_uuid())
    .bind(&via)
    .bind(N)
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::raw_sql("ANALYZE crm.company; ANALYZE crm.person")
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx
}

async fn compiled(
    fx: &Fx,
    registry: &'static FieldRegistry,
    select: &'static str,
    request: Value,
) -> QueryBuilder<Postgres> {
    let cx = fx.cx(member(1));
    let request: QueryRequest = serde_json::from_value(request).unwrap();
    let q = registry.validate(&request, user(1)).unwrap();
    let refs = ResolvedRefs::new();
    let zone = jiff::tz::TimeZone::UTC;
    let env = QueryEnv::new(cx.principal(), fx.graph.registry(), cx.now(), &refs).with_zone(&zone);
    compile_list(registry, &q, &env, select).unwrap()
}

async fn plan_of(fx: &Fx, mut qb: QueryBuilder<Postgres>) -> String {
    let sql = format!("EXPLAIN (COSTS off) {}", qb.sql().as_str());
    let args = qb.build().take_arguments().unwrap().unwrap();
    let rows = sqlx::query_with(sqlx::AssertSqlSafe(sql), args)
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    rows.iter()
        .map(|r| r.get::<String, _>(0))
        .collect::<Vec<_>>()
        .join("\n")
}

async fn ids(fx: &Fx, mut qb: QueryBuilder<Postgres>) -> BTreeSet<Uuid> {
    qb.build()
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| r.get::<Uuid, _>("id"))
        .collect()
}

fn name_filter(term: &str) -> Value {
    json!({"filter": {"field": "name", "op": "contains", "value": term}, "limit": 200})
}

#[tokio::test]
async fn the_company_name_filter_uses_the_plain_trigram_index() {
    let fx = seed().await;
    let plan = plan_of(
        &fx,
        compiled(&fx, companies(), COMPANY_SELECT, name_filter("zzqxacme")).await,
    )
    .await;
    assert_plan_uses_index(&plan, "company_name_trgm_plain");
    assert_plan_lacks(&plan, "Seq Scan on company");
}

#[tokio::test]
async fn the_person_name_filter_uses_the_plain_trigram_index() {
    let fx = seed().await;
    let plan = plan_of(
        &fx,
        compiled(&fx, people(), PERSON_SELECT, name_filter("zzqxzhang")).await,
    )
    .await;
    assert_plan_uses_index(&plan, "person_name_trgm_plain");
    assert_plan_lacks(&plan, "Seq Scan on person");
}

#[tokio::test]
async fn the_default_company_sort_walks_the_list_index() {
    let fx = seed().await;
    let plan = plan_of(
        &fx,
        compiled(&fx, companies(), COMPANY_SELECT, json!({"limit": 50})).await,
    )
    .await;
    assert_plan_uses_index(&plan, "company_list_name_idx");
    assert_plan_lacks(&plan, "Sort Key: c.name");
}

#[tokio::test]
async fn the_name_filter_matches_mixed_case_names_as_the_lower_like_variant() {
    let fx = seed().await;
    for term in [
        "zzqxacme",
        "ZZQXACME",
        "ZzQx",
        "rocket 5",
        "Fictional Co 0a",
    ] {
        let new = ids(
            &fx,
            compiled(&fx, companies(), COMPANY_SELECT, name_filter(term)).await,
        )
        .await;
        let old: BTreeSet<Uuid> = sqlx::query_scalar(
            "SELECT id FROM crm.company WHERE deleted_at IS NULL AND archived_at IS NULL
               AND lower(name) LIKE '%' || lower($1) || '%'",
        )
        .bind(term)
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
        .into_iter()
        .collect();
        assert_eq!(new, old, "company term {term}");
        assert!(
            term != "zzqxacme" || new.len() == 20,
            "{term}: {}",
            new.len()
        );
    }
    let new = ids(
        &fx,
        compiled(&fx, people(), PERSON_SELECT, name_filter("ZZQXzhang")).await,
    )
    .await;
    let old: BTreeSet<Uuid> = sqlx::query_scalar(
        "SELECT id FROM crm.person WHERE deleted_at IS NULL AND archived_at IS NULL
           AND lower(full_name) LIKE '%zzqxzhang%'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
    .into_iter()
    .collect();
    assert_eq!(new, old);
    assert_eq!(new.len(), 20);
}
