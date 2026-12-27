//! The fixture set behind the pinned-rows tests (plan 2026-12-02-search-indexer-batch, A1 and B0):
//! the same entities and the same provider changes, indexed one by one (`indexer_pinned.rs`) or in
//! one batch (`indexer_batch.rs`), must leave the same rows.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use sqlx::query_as;
use uuid::Uuid;
use wrapt_search::IndexOutcome;
use wrapt_search_api::{Anchor, DocAcl, Part, SearchDoc};

use super::{Env, Fixture, FixtureProvider};

/// Entity `n` (1..=10), with a fixed id so the order of ids is the order of `n`.
pub fn id(n: u128) -> Uuid {
    Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0000 + n)
}

/// The ids of the scenario, in the order they are indexed.
pub fn ids() -> Vec<Uuid> {
    (1..=10).map(id).collect()
}

/// The principal the restricted entity names.
pub fn reader() -> Uuid {
    Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0f01)
}

fn topic(title: &str, t_ms: u64) -> SearchDoc {
    SearchDoc::main(title, DocAcl::org()).with_part(Part::Topic, Some(Anchor::Topic { t_ms }))
}

/// Phase 1: what the index holds before the run (entities 2, 3, 4, 5, 6, 8 and 9).
pub fn put_before(provider: &FixtureProvider) {
    provider.put(id(2), Fixture::widget(2, "Bravo old"));
    provider.put(id(3), Fixture::widget(3, "Charlie"));
    provider.put(id(4), Fixture::widget(4, "Delta"));
    provider.put(id(5), Fixture::widget(5, "Echo"));
    provider.put(id(6), Fixture::widget(6, "Foxtrot").version(5));
    provider.put(
        id(8),
        Fixture::widget(8, "Hotel").docs(vec![
            SearchDoc::main("Hotel", DocAcl::org()).with_body("lobby"),
            topic("Hotel topic", 1000),
        ]),
    );
    provider.put(id(9), Fixture::widget(9, "India"));
}

/// Indexes what `put_before` set, one entity at a time.
pub async fn index_before(e: &Env, provider: &FixtureProvider) {
    for n in [2, 3, 4, 5, 6, 8, 9] {
        e.indexer
            .index_entity(&e.cx, provider, id(n))
            .await
            .unwrap();
    }
}

/// Phase 2: what the provider reports during the run.
pub fn put_after(provider: &FixtureProvider) {
    // 1: new
    provider.put(id(1), Fixture::widget(1, "Alpha"));
    // 2: changed
    provider.put(id(2), Fixture::widget(2, "Bravo new").version(2));
    // 3: unchanged (as it is)
    // 4: gone
    provider.remove(id(4));
    // 5: an empty set
    provider.put(id(5), Fixture::widget(5, "Echo").docs(vec![]));
    // 6: older than the stored version
    provider.put(id(6), Fixture::widget(6, "Foxtrot older").version(3));
    // 7: new, restricted to one reader
    provider.put(
        id(7),
        Fixture::widget(7, "Golf").docs(vec![SearchDoc::main(
            "Golf",
            DocAcl::restricted(vec![reader()]),
        )]),
    );
    // 8: three parts instead of two
    provider.put(
        id(8),
        Fixture::widget(8, "Hotel").version(2).docs(vec![
            SearchDoc::main("Hotel", DocAcl::org()).with_body("lobby"),
            topic("Hotel topic", 1000),
            topic("Hotel topic", 2000),
        ]),
    );
    // 9: a new version with the same content
    provider.put(id(9), Fixture::widget(9, "India").version(4));
    // 10: unknown to the provider and never indexed
}

/// What each entity's index call must answer on the run, in `ids()` order.
pub fn expected_outcomes() -> Vec<IndexOutcome> {
    vec![
        IndexOutcome::Indexed(1),
        IndexOutcome::Indexed(1),
        IndexOutcome::Unchanged,
        IndexOutcome::Deleted,
        IndexOutcome::Deleted,
        IndexOutcome::Stale,
        IndexOutcome::Indexed(1),
        IndexOutcome::Indexed(3),
        IndexOutcome::Unchanged,
        IndexOutcome::Deleted,
    ]
}

/// Every stored column that does not depend on time or on a random id, one line per row.
pub async fn snapshot(e: &Env) -> String {
    let docs: Vec<(
        String,
        String,
        String,
        String,
        String,
        String,
        i64,
        String,
        String,
    )> = query_as(
        "SELECT ref, module, kind, part, title, visibility::text, source_version, \
               coalesce(acl_principals::text, ''), \
               coalesce(anchor::text, '') || ' ' || left(encode(doc_sha256, 'hex'), 8) \
             FROM search.document ORDER BY ref, part, anchor::text, title",
    )
    .fetch_all(e.pool())
    .await
    .unwrap();
    let states: Vec<(String, String, String, i64)> = query_as(
        "SELECT entity_id::text, ref, kind, source_version FROM search.entity_state \
         ORDER BY entity_id",
    )
    .fetch_all(e.pool())
    .await
    .unwrap();
    let mut out = String::new();
    for (r, module, kind, part, title, vis, version, acl, anchor_hash) in docs {
        out.push_str(&format!(
            "doc {r} {module}/{kind} {part} {title:?} {vis} v{version} acl={acl} {anchor_hash}\n"
        ));
    }
    for (entity, r, kind, version) in states {
        out.push_str(&format!(
            "state {} {r:?} {kind:?} v{version}\n",
            &entity[entity.len() - 4..]
        ));
    }
    out
}

/// The rows after the scenario, recorded on the unchanged one-by-one indexer.
pub const EXPECTED: &str = r#"doc WG-1 widgets/widget main "Alpha" org v1 acl={}  010428d2
doc WG-2 widgets/widget main "Bravo new" org v2 acl={}  00c90712
doc WG-3 widgets/widget main "Charlie" org v1 acl={}  63f81374
doc WG-6 widgets/widget main "Foxtrot" org v5 acl={}  ea17b74f
doc WG-7 widgets/widget main "Golf" restricted v1 acl={01920000-0000-7000-8000-000000000f01}  20a12d5c
doc WG-8 widgets/widget main "Hotel" org v2 acl={}  c51b01f2
doc WG-8 widgets/widget topic "Hotel topic" org v2 acl={} {"t_ms": 1000, "type": "topic"} efd7ba09
doc WG-8 widgets/widget topic "Hotel topic" org v2 acl={} {"t_ms": 2000, "type": "topic"} ac0e9030
doc WG-9 widgets/widget main "India" org v4 acl={}  eed88015
state 0001 "WG-1" "widget" v1
state 0002 "WG-2" "widget" v2
state 0003 "WG-3" "widget" v1
state 0004 "WG-4" "widget" v1
state 0005 "WG-5" "widget" v1
state 0006 "WG-6" "widget" v5
state 0007 "WG-7" "widget" v1
state 0008 "WG-8" "widget" v2
state 0009 "WG-9" "widget" v4
state 000a "" "" v-1
"#;
