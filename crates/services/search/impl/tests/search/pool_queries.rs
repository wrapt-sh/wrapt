//! A query never holds two connections at once, so concurrent searches on a small pool cannot
//! starve each other. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use support::corpus::{World, alice_p, cx_for, request, world};
use wrapt_db::Db;
use wrapt_search::{Search, SearchDeps};
use wrapt_search_api::SearchService;

/// The world's search service over a pool of `size` connections with a short acquire timeout.
async fn small_pool(w: &World, size: u32) -> Search {
    let pool = Db::pool_options(size, Duration::from_secs(2))
        .connect_with(w.w.env.test.connect_options())
        .await
        .unwrap();
    let db = Db::from_pool(pool, Duration::from_secs(30));
    Search::new(SearchDeps {
        db,
        graph: w.w.graph.clone(),
        projects: None,
    })
}

#[tokio::test]
async fn a_search_completes_on_a_one_connection_pool() {
    let w = world().await;
    let a = w.add("pooled gadget").await;
    let search = small_pool(&w, 1).await;
    let cx = cx_for(alice_p());
    // by words, and by reference (which also resolves the reference in the graph)
    let by_words = search.query(&cx, request("pooled gadget")).await.unwrap();
    assert_eq!(by_words.groups[0].items.len(), 1);
    let q = a.reference.to_string();
    let by_ref = search.query(&cx, request(&q)).await.unwrap();
    assert_eq!(by_ref.groups[0].items.len(), 1);
}

#[tokio::test]
async fn concurrent_searches_on_a_two_connection_pool_all_complete() {
    let w = world().await;
    let a = w.add("pooled gadget").await;
    let search = small_pool(&w, 2).await;
    let q = a.reference.to_string();
    let mut tasks = Vec::new();
    for i in 0..10 {
        let search = search.clone();
        let q = if i % 2 == 0 {
            "pooled gadget".to_owned()
        } else {
            q.clone()
        };
        tasks.push(tokio::spawn(async move {
            search.query(&cx_for(alice_p()), request(&q)).await
        }));
    }
    for task in tasks {
        let results = task.await.unwrap().expect("no pool timeout");
        assert_eq!(results.groups[0].items.len(), 1);
    }
}
