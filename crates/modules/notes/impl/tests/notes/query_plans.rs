//! Plans of the notes text search and the trash list (performance plan PF-11, PF-16): rare terms
//! use the body trigram index, the per-batch page count uses `note_trash_batch_idx`, and the `q`
//! predicate keeps what the old scalar-subselect predicate matched.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use serde_json::json;
use sqlx::{Execute, Postgres, QueryBuilder, Row};
use uuid::Uuid;
use wrapt_core::query::QueryRequest;
use wrapt_http::query::{QueryEnv, ResolvedRefs, compile_list};
use wrapt_notes::plan_testing::{SUMMARY_COLUMNS, fields};
use wrapt_testkit::explain::{assert_plan_lacks, assert_plan_uses_index};

use crate::support::{Fx, user};

const MEMBER: u128 = 2;

/// `n` pages in one workspace; the bodies are distinct hex noise, so a term with a `z`, `q` or `x` is rare.
/// Page 1 has `zzqxalpha` in the title only, page 2 in the body only, page 3 in both.
async fn seed(n: i64) -> Fx {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let via = json!({"type": "user", "user_id": user(1)});
    sqlx::query(
        "INSERT INTO notes.note (id, number, space_id, rank, title, owner_id, created_at, created_by,
            created_via, updated_at, updated_by, updated_via)
         SELECT md5('note-' || g)::uuid, 10000 + g, $1, 'a' || lpad(g::text, 8, '0'),
            CASE g WHEN 1 THEN 'Fictional zzqxalpha title' WHEN 3 THEN 'Both zzqxalpha' ELSE 'Fictional page ' || g END,
            $2, now(), $2, $3, now(), $2, $3
           FROM generate_series(1, $4) g",
    )
    .bind(space.id.as_uuid())
    .bind(user(1).as_uuid())
    .bind(&via)
    .bind(n)
    .execute(fx.test.admin())
    .await
    .unwrap();
    // Bodies of about 1.8 KB, stored inline, one to a page: the heap is as wide as real pages, so
    // the planner weighs a trigram scan against a scan of that heap.
    sqlx::raw_sql("ALTER TABLE notes.projection SET (fillfactor = 30)")
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO notes.projection (note_id, doc_seq, markdown, doc_json, plain_text, outline,
            block_index, refs, sections, size_bytes, projected_at)
         SELECT md5('note-' || g)::uuid, 1, '', '{}', (SELECT string_agg(md5(g::text || '-' || i), '') FROM generate_series(1, 56) i) ||
            coalesce(CASE g WHEN 2 THEN ' zzqxalpha body' WHEN 3 THEN ' zzqxalpha body' WHEN 4 THEN ' 100% sure_thing' END, '') ,
            '[]', '{}', '[]', '[]', 0, now()
           FROM generate_series(1, $1) g",
    )
    .bind(n)
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::raw_sql("ANALYZE notes.note; ANALYZE notes.projection")
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx
}

async fn compiled(fx: &Fx, text: &str) -> QueryBuilder<Postgres> {
    let cx = fx.cx_of(MEMBER).await;
    let request: QueryRequest =
        serde_json::from_value(json!({"text": text, "limit": 200})).unwrap();
    let q = fields().validate(&request, user(MEMBER)).unwrap();
    let refs = ResolvedRefs::new();
    let zone = jiff::tz::TimeZone::UTC;
    let env = QueryEnv::new(cx.principal(), fx.graph.registry(), cx.now(), &refs).with_zone(&zone);
    compile_list(fields(), &q, &env, SUMMARY_COLUMNS).unwrap()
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

async fn new_ids(fx: &Fx, text: &str) -> BTreeSet<Uuid> {
    let mut qb = compiled(fx, text).await;
    qb.build()
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| r.get::<Uuid, _>("id"))
        .collect()
}

/// The pre-PF1 predicate: `ILIKE` over the title and a scalar subselect of the body.
async fn old_ids(fx: &Fx, text: &str) -> BTreeSet<Uuid> {
    let pattern = format!(
        "%{}%",
        text.replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    );
    sqlx::query_scalar::<_, Uuid>(
        "SELECT n.id FROM notes.note n WHERE n.deleted_at IS NULL AND n.archived_at IS NULL AND
         (n.title ILIKE $1 ESCAPE '\\' OR
          (SELECT pr.plain_text FROM notes.projection pr WHERE pr.note_id = n.id) ILIKE $1 ESCAPE '\\')",
    )
    .bind(pattern)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
    .into_iter()
    .collect()
}

#[tokio::test]
async fn a_rare_term_uses_the_body_trigram_index() {
    let fx = seed(2000).await;
    let plan = plan_of(&fx, compiled(&fx, "zzqxalpha").await).await;
    assert_plan_uses_index(&plan, "projection_plain_text_trgm");
    assert_plan_lacks(&plan, "Seq Scan on projection");
}

#[tokio::test]
async fn the_search_matches_titles_bodies_and_both_as_before() {
    let fx = seed(60).await;
    let marked = |ids: &BTreeSet<Uuid>| ids.len();
    for term in [
        "zzqxalpha",
        "ZZQXALPHA",
        "alpha body",
        "100%",
        "sure_thing",
        "sure%thing",
        "Fictional",
        "nothing-here",
        "_",
        "%",
    ] {
        assert_eq!(new_ids(&fx, term).await, old_ids(&fx, term).await, "{term}");
    }
    // not vacuous: title only (1), body only (2), both (3)
    let ids = new_ids(&fx, "zzqxalpha").await;
    assert_eq!(marked(&ids), 3);
    let title = new_ids(&fx, "zzqxalpha title").await;
    let body = new_ids(&fx, "zzqxalpha body").await;
    assert_eq!((title.len(), body.len()), (1, 2));
    assert!(title.is_disjoint(&body));
}

#[tokio::test]
async fn the_trash_list_counts_each_batch_through_the_batch_index() {
    let fx = seed(2000).await;
    // 50 trashed batches of 4 pages: the first of each batch is the root.
    sqlx::query(
        "UPDATE notes.note SET deleted_at = now(), trash_batch = md5('batch-' || ((number - 10000) / 4))::uuid
          WHERE number - 10000 BETWEEN 100 AND 299",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::raw_sql("ANALYZE notes.note")
        .execute(fx.test.admin())
        .await
        .unwrap();
    // `page_trash_list` (crates/modules/notes/impl/src/pages.rs), the Content predicate replaced
    // by the visibility column it narrows.
    let plan = plan_with_sql(
        &fx,
        "SELECT n.id, n.number, n.title, n.icon, n.space_id, n.deleted_at, n.updated_by,
                (SELECT count(*) FROM notes.note b WHERE b.trash_batch = n.trash_batch) AS pages
         FROM notes.note n
         WHERE n.deleted_at IS NOT NULL
           AND (n.parent_id IS NULL OR NOT EXISTS (
                 SELECT 1 FROM notes.note p
                  WHERE p.id = n.parent_id AND p.trash_batch = n.trash_batch))
           AND n.visibility = 'org' ORDER BY n.deleted_at DESC, n.id LIMIT 500",
    )
    .await;
    assert_plan_uses_index(&plan, "note_trash_batch_idx");
    assert_plan_lacks(&plan, "Seq Scan on note b");
}

async fn plan_with_sql(fx: &Fx, sql: &str) -> String {
    wrapt_testkit::explain::explain(&mut fx.test.admin().acquire().await.unwrap(), sql).await
}
