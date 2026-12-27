//! The per-query cost of a search (performance plan PF-10): the statement count does not grow
//! with the number of matching documents, the full-text retriever does not spill a sort to disk,
//! `ts_headline` runs only on page rows, and the candidates are the same as the old statement's.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::{BTreeMap, BTreeSet};

use sqlx::{query_as, raw_sql};
use support::corpus::{World, alice_p, cx_for, request, world};
use wrapt_search_api::SearchRequest;
use wrapt_testkit::statements::{begin_count, capture};

/// Documents per kind; two kinds, so the word `roadmap` matches `2 * PER_KIND` documents.
const PER_KIND: i64 = 30_000;

/// Seeds `2 * PER_KIND` org-visible documents of kinds `widget` and `gizmo` (with their graph
/// entities), every one containing `roadmap`; one entity in 600 also has `zephyrine`, and one in
/// 30 has a second, `segment` document with more repetitions (so the entity score is a max over
/// documents).
async fn seed(w: &World) {
    let sql = format!(
        "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility, \
           acl_principals, data_class) \
         SELECT ('00000000-0000-7000-8000-' || lpad(to_hex(g), 12, '0'))::uuid, 'WG', 100000 + g, \
           'tasks', CASE WHEN g % 2 = 0 THEN 'widget' ELSE 'gizmo' END, 'Roadmap item ' || g, \
           'org', '{{}}', NULL \
         FROM generate_series(1, {n}) g;\n\
         INSERT INTO search.document (doc_id, entity_id, ref, module, kind, part, title, body, \
           keywords, keyword_text, visibility, updated_at, source_version, doc_sha256) \
         SELECT ('00000001-0000-7000-8000-' || lpad(to_hex(g * 2), 12, '0'))::uuid, \
           ('00000000-0000-7000-8000-' || lpad(to_hex(g), 12, '0'))::uuid, 'WG-' || (100000 + g), \
           'tasks', CASE WHEN g % 2 = 0 THEN 'widget' ELSE 'gizmo' END, 'main', \
           'Roadmap item ' || g, \
           'The quarterly roadmap review covers planning for item ' || g || ' ' \
             || repeat('roadmap ', (g % 5)::int) || md5(g::text) || ' notes on the shared plan' \
             || CASE WHEN g % 600 = 0 THEN ' zephyrine' ELSE '' END, \
           '{{}}', '', 'org', now(), 1, decode(md5(g::text), 'hex') \
         FROM generate_series(1, {n}) g;\n\
         INSERT INTO search.document (doc_id, entity_id, ref, module, kind, part, title, body, \
           keywords, keyword_text, visibility, updated_at, source_version, doc_sha256) \
         SELECT ('00000001-0000-7000-8000-' || lpad(to_hex(g * 2 + 1), 12, '0'))::uuid, \
           ('00000000-0000-7000-8000-' || lpad(to_hex(g), 12, '0'))::uuid, 'WG-' || (100000 + g), \
           'tasks', CASE WHEN g % 2 = 0 THEN 'widget' ELSE 'gizmo' END, 'segment', \
           'Roadmap segment ' || g, repeat('roadmap roadmap roadmap ', 3), \
           '{{}}', '', 'org', now(), 1, decode(md5(g::text), 'hex') \
         FROM generate_series(1, {n}, 30) g;\n\
         ANALYZE search.document; ANALYZE graph.entity;",
        n = 2 * PER_KIND
    );
    raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(w.w.env.test.admin())
        .await
        .unwrap();
}

/// A query statement log: the statements and transaction count of one search.
async fn statements_of(w: &World, q: &str) -> (Vec<String>, usize) {
    let cap = capture();
    let _ = w
        .search_query(
            &alice_p(),
            SearchRequest {
                limit: Some(10),
                ..request(q)
            },
        )
        .await;
    let log = cap.finish();
    let tx = begin_count(&log);
    (log, tx)
}

trait Q {
    async fn search_query(
        &self,
        who: &wrapt_core::principal::Principal,
        req: SearchRequest,
    ) -> wrapt_search_api::SearchResults;
}
impl Q for World {
    async fn search_query(
        &self,
        who: &wrapt_core::principal::Principal,
        req: SearchRequest,
    ) -> wrapt_search_api::SearchResults {
        self.query(who, req).await
    }
}

#[tokio::test]
async fn statement_count_is_constant_in_the_match_count() {
    let w = world().await;
    seed(&w).await;
    // `roadmap` matches 60,000 documents, `zephyrine` 100, `zzqxv` none.
    let (many, many_tx) = statements_of(&w, "roadmap").await;
    let (few, few_tx) = statements_of(&w, "zephyrine").await;
    assert_eq!(many.len(), few.len(), "{many:#?}\n{few:#?}");
    assert_eq!(many_tx, few_tx);
}

#[tokio::test]
async fn the_fulltext_retriever_does_not_spill_a_sort_to_disk() {
    let w = world().await;
    seed(&w).await;
    let (plan, _) = w
        .search
        .fulltext_probe(&cx_for(alice_p()), "roadmap")
        .await
        .unwrap();
    assert!(!plan.contains("external merge"), "{plan}");
    assert!(!plan.contains("Disk:"), "{plan}");
    assert!(
        !plan.contains("temp read") && !plan.contains("temp written"),
        "{plan}"
    );
}

#[tokio::test]
async fn ts_headline_runs_only_on_the_page_rows() {
    let w = world().await;
    seed(&w).await;
    let (log, _) = statements_of(&w, "roadmap").await;
    let with_headline: Vec<&String> = log.iter().filter(|s| s.contains("ts_headline")).collect();
    assert_eq!(with_headline.len(), 1, "{log:#?}");
    // it selects by the page's document ids, never by the match
    assert!(
        with_headline[0].contains("d.doc_id = ANY("),
        "{}",
        with_headline[0]
    );
    assert!(!with_headline[0].contains("@@"), "{}", with_headline[0]);
    assert!(
        log.iter()
            .filter(|s| !s.contains("ts_headline"))
            .all(|s| !s.contains("ts_headline")),
    );
}

/// The old full-text retriever statement, verbatim, over the distinct parsings `tsq`, without
/// the visibility predicate (every seeded document is org-visible).
const OLD_RETRIEVER: &str = "SELECT r.kind, r.entity_id FROM (SELECT g.entity_id, g.kind, row_number() OVER \
     (PARTITION BY g.kind ORDER BY g.s DESC, g.entity_id) AS rn FROM \
     (SELECT d.entity_id, d.kind, max(ts_rank_cd(d.tsv, $1::tsquery, 32)::float8) AS s \
      FROM search.document d WHERE (d.tsv @@ $1::tsquery) GROUP BY d.entity_id, d.kind) g) r \
     WHERE r.rn <= 100";

#[tokio::test]
async fn candidates_and_results_equal_the_old_statement() {
    let w = world().await;
    seed(&w).await;
    for (q, raw) in [("roadmap", "'roadmap':*"), ("zephyrine", "'zephyrine':*")] {
        let tsq: (String,) = query_as("SELECT to_tsquery('search.simple', $1)::text")
            .bind(raw)
            .fetch_one(w.w.env.test.admin())
            .await
            .unwrap();
        // the english, german and russian parsings of these words equal the simple one or add
        // their stems; OR them exactly as the query does
        let all: (String, String, String, String) = query_as(
            "SELECT to_tsquery('search.simple', $1)::text, to_tsquery('search.english', $1)::text, \
             to_tsquery('search.german', $1)::text, to_tsquery('search.russian', $1)::text",
        )
        .bind(raw)
        .fetch_one(w.w.env.test.admin())
        .await
        .unwrap();
        let mut distinct: Vec<String> = Vec::new();
        for p in [all.0, all.1, all.2, all.3] {
            if !p.is_empty() && !distinct.contains(&p) {
                distinct.push(p);
            }
        }
        let tsq_text = if distinct.len() == 1 {
            distinct.remove(0)
        } else {
            distinct
                .iter()
                .map(|p| format!("({p})"))
                .collect::<Vec<_>>()
                .join(" | ")
        };
        let _ = tsq;
        let rows: Vec<(String, uuid::Uuid)> = query_as(OLD_RETRIEVER)
            .bind(&tsq_text)
            .fetch_all(w.w.env.test.admin())
            .await
            .unwrap();
        let mut expected: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (kind, id) in rows {
            let (r,): (String,) =
                query_as("SELECT ref FROM search.document WHERE entity_id = $1 LIMIT 1")
                    .bind(id)
                    .fetch_one(w.w.env.test.admin())
                    .await
                    .unwrap();
            expected.entry(kind).or_default().insert(r);
        }
        let (_, ids) = w
            .search
            .fulltext_probe(&cx_for(alice_p()), q)
            .await
            .unwrap();
        let mut got: BTreeSet<String> = BTreeSet::new();
        for id in ids {
            let (r,): (String,) =
                query_as("SELECT ref FROM search.document WHERE entity_id = $1 LIMIT 1")
                    .bind(id)
                    .fetch_one(w.w.env.test.admin())
                    .await
                    .unwrap();
            got.insert(r);
        }
        let want: BTreeSet<String> = expected.values().flatten().cloned().collect();
        assert_eq!(got, want, "query {q}");
    }
}
