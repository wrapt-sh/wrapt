//! `SearchService::purge_module`: every document of one module goes, other modules stay, a second
//! call deletes nothing. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::corpus::{alice_p, cx_for, request, world};
use wrapt_search_api::SearchService;

#[tokio::test]
async fn purging_a_module_deletes_its_documents_and_states_only_and_is_idempotent() {
    let w = world().await;
    let gone = w.add("purgeable gadget").await;
    let kept = w.add("surviving gadget").await;
    let pool = w.w.env.test.admin();
    // The second entity belongs to another module.
    sqlx::query("UPDATE search.document SET module = 'other' WHERE entity_id = $1")
        .bind(kept.id)
        .execute(pool)
        .await
        .unwrap();
    // Records that wait to be indexed go too.
    for module in ["tasks", "other"] {
        sqlx::query("SELECT wrapt_api_v1.search_queue($1, $2)")
            .bind(module)
            .bind([uuid::Uuid::now_v7()])
            .execute(pool)
            .await
            .unwrap();
    }
    let cx = cx_for(alice_p());

    let n = w.search.purge_module(&cx, "tasks").await.unwrap();
    assert_eq!(n, 1);
    let docs: Vec<(String,)> = sqlx::query_as("SELECT module FROM search.document")
        .fetch_all(pool)
        .await
        .unwrap();
    assert_eq!(docs, [("other".to_owned(),)]);
    let waiting: Vec<(String,)> = sqlx::query_as("SELECT module FROM search.queue")
        .fetch_all(pool)
        .await
        .unwrap();
    assert_eq!(waiting, [("other".to_owned(),)]);
    let states: i64 =
        sqlx::query_scalar("SELECT count(*) FROM search.entity_state WHERE entity_id = $1")
            .bind(gone.id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(states, 0);
    let res = w.search.query(&cx, request("purgeable")).await.unwrap();
    assert!(res.groups.iter().all(|g| g.items.is_empty()));

    assert_eq!(w.search.purge_module(&cx, "tasks").await.unwrap(), 0);
    assert_eq!(w.search.purge_module(&cx, "other").await.unwrap(), 1);
}

/// The first index of an entity whose provider read happened before the purge: `purge_module`
/// waits for the indexer (a per-module advisory lock, shared by indexers and exclusive for the
/// purge), so the document the indexer commits cannot outlive the purge (PL7 review fix 5).
#[tokio::test(flavor = "multi_thread")]
async fn purge_module_waits_for_an_indexer_that_read_before_it_and_leaves_no_document() {
    use std::time::Duration;

    use support::system_cx;

    let w = world().await;
    let seed = w.add("first index gadget").await;
    let pool = w.w.env.test.admin();
    // Make the entity look never indexed: the indexer's lock row does not exist yet.
    sqlx::query("DELETE FROM search.document WHERE entity_id = $1")
        .bind(seed.id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM search.entity_state WHERE entity_id = $1")
        .bind(seed.id)
        .execute(pool)
        .await
        .unwrap();

    // The indexer reads the entity and is held before it can write.
    let gate = w.w.provider.gate_next_documents();
    let indexer = {
        let (indexer, id) = (w.w.env.indexer.clone(), seed.id);
        let provider = w.w.provider.clone();
        tokio::spawn(async move {
            indexer
                .index_entity(&system_cx(), provider.as_ref(), id)
                .await
        })
    };
    gate.reached.notified().await;

    let search = w.search.clone();
    let mut purge = tokio::spawn(async move { search.purge_module(&system_cx(), "tasks").await });
    assert!(
        tokio::time::timeout(Duration::from_millis(500), &mut purge)
            .await
            .is_err(),
        "the purge waits for the indexer in flight"
    );
    gate.release.notify_one();
    indexer.await.unwrap().unwrap();
    assert_eq!(
        purge.await.unwrap().unwrap(),
        1,
        "the purge saw its document"
    );
    let docs: i64 = sqlx::query_scalar("SELECT count(*) FROM search.document")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(docs, 0);
    let states: i64 = sqlx::query_scalar("SELECT count(*) FROM search.entity_state")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(states, 0);
}
