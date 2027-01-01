//! Keyset paging, group cursors, `t0` and the snapshot barrier (plan T4.2). Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use support::corpus::{
    Added, World, alice_p, cx_at, group, refs, request, titles, world, world_with,
};
use uuid::Uuid;
use wrapt_graph::Acl;
use wrapt_search::{Cursor, QueryHook, QueryHooks};
use wrapt_search_api::{Group, SearchDoc, SearchError, SearchRequest, SearchService};

fn flat(q: &str, limit: u32, cursor: Option<String>) -> SearchRequest {
    SearchRequest {
        limit: Some(limit),
        cursor,
        ..request(q)
    }
}

/// Every page of a flat query: (references per page, score per reference).
async fn pages(w: &World, q: &str, limit: u32) -> (Vec<Vec<String>>, HashMap<String, f64>) {
    let mut all = Vec::new();
    let mut scores = HashMap::new();
    let mut cursor = None;
    loop {
        let r = w.query(&alice_p(), flat(q, limit, cursor.take())).await;
        for hit in &r.groups[0].items {
            scores.insert(hit.reference.clone(), hit.score);
        }
        all.push(refs(&r));
        match r.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
        assert!(all.len() < 200, "paging does not end");
    }
    (all, scores)
}

async fn many(w: &World, n: usize, title: impl Fn(usize) -> String) -> Vec<Added> {
    let mut out = Vec::new();
    for i in 0..n {
        out.push(w.add(&title(i)).await);
    }
    out
}

#[tokio::test]
async fn pages_are_disjoint_and_complete() {
    let w = world().await;
    let added = many(&w, 23, |i| format!("Roadmap item {i}")).await;
    let (pages, _) = pages(&w, "roadmap", 5).await;
    assert_eq!(
        pages.iter().map(Vec::len).collect::<Vec<_>>(),
        [5, 5, 5, 5, 3]
    );
    let seen: HashSet<_> = pages.concat().into_iter().collect();
    assert_eq!(seen.len(), 23);
    let want: HashSet<_> = added.iter().map(|a| a.reference.to_string()).collect();
    assert_eq!(seen, want);
}

#[tokio::test]
async fn equal_scores_are_ordered_by_entity_id() {
    let w = world().await;
    // identical documents: the same title, the same time, so equal scores
    let mut added = many(&w, 12, |_| "Tie widget".to_owned()).await;
    added.sort_by_key(|a| a.id);
    let (pages, scores) = pages(&w, "tie widget", 4).await;
    let order: Vec<String> = pages.concat();
    let want: Vec<String> = added.iter().map(|a| a.reference.to_string()).collect();
    assert_eq!(order, want);
    let distinct: HashSet<u64> = scores.values().map(|s| s.to_bits()).collect();
    assert_eq!(distinct.len(), 1, "the fixture must tie");
}

#[tokio::test]
async fn an_insert_and_a_delete_between_pages_neither_repeat_nor_skip_unchanged_entities() {
    let w = world().await;
    let added = many(&w, 12, |i| format!("Roadmap number {i}")).await;
    let first = w.query(&alice_p(), flat("roadmap", 4, None)).await;
    let page1 = refs(&first);
    // a stronger entity appears and an entity of page 1 is deleted
    w.add("Roadmap roadmap roadmap").await;
    let victim = added
        .iter()
        .find(|a| a.reference.to_string() == page1[1])
        .unwrap();
    w.w.provider.remove(victim.id);
    w.reindex(victim.id).await;

    let mut seen: Vec<String> = page1.clone();
    let mut cursor = first.next_cursor;
    while let Some(c) = cursor.take() {
        let r = w.query(&alice_p(), flat("roadmap", 4, Some(c))).await;
        seen.extend(refs(&r));
        cursor = r.next_cursor;
    }
    let unique: HashSet<_> = seen.iter().collect();
    assert_eq!(unique.len(), seen.len(), "a repeat: {seen:?}");
    // every unchanged entity was returned exactly once (the deleted one is on page 1 already)
    for a in &added {
        assert!(
            seen.contains(&a.reference.to_string()),
            "{} skipped",
            a.reference
        );
    }
}

#[tokio::test]
async fn the_admission_window_never_changes_a_score_and_never_repeats() {
    let w = world().await;
    // 150 entities that all match by full text with the same strength
    let added = many(&w, 150, |i| format!("Zephyr report {i:03}")).await;
    let first = w.query(&alice_p(), flat("zephyr", 40, None)).await;
    let mut scores: HashMap<String, f64> = first.groups[0]
        .items
        .iter()
        .map(|h| (h.reference.clone(), h.score))
        .collect();
    let mut seen = refs(&first);
    // a late entity beyond the window becomes much stronger and enters the top 100
    let late = added.last().unwrap();
    w.replace_docs(
        late,
        vec![
            SearchDoc::main(
                "Zephyr zephyr zephyr",
                support::corpus::doc_acl(&Acl::org()),
            )
            .with_keywords(["ZEPHYR"]),
        ],
    )
    .await;
    let mut cursor = first.next_cursor;
    while let Some(c) = cursor.take() {
        let r = w.query(&alice_p(), flat("zephyr", 40, Some(c))).await;
        for hit in &r.groups[0].items {
            if let Some(before) = scores.insert(hit.reference.clone(), hit.score) {
                assert_eq!(
                    before.to_bits(),
                    hit.score.to_bits(),
                    "{} changed",
                    hit.reference
                );
            }
        }
        seen.extend(refs(&r));
        cursor = r.next_cursor;
    }
    let unique: HashSet<_> = seen.iter().collect();
    assert_eq!(unique.len(), seen.len(), "a repeat");
    // the window bounds the list: at most 100 entities of the kind are reachable
    assert!(seen.len() <= 100, "{}", seen.len());
}

#[tokio::test]
async fn entities_admitted_by_one_retriever_each_are_scored_counted_and_paged() {
    let w = world().await;
    // full text only: the word is in the body, which the trigram retriever does not read
    let body = w
        .add_as("Weekly sync", "note", Acl::org(), |acl| {
            vec![SearchDoc::main("Weekly sync", acl).with_body("we discussed northwind today")]
        })
        .await;
    // trigram only: a typo of the query
    let typo = w
        .add_as("Nortwind notes", "note", Acl::org(), |acl| {
            vec![SearchDoc::main("Nortwind notes", acl)]
        })
        .await;
    // full text and trigram: the title
    let title = w
        .add_as("Northwind pilot", "note", Acl::org(), |acl| {
            vec![SearchDoc::main("Northwind pilot", acl)]
        })
        .await;
    let r = w
        .query(
            &alice_p(),
            SearchRequest {
                group: Group::Kind,
                limit: Some(5),
                ..request("northwind")
            },
        )
        .await;
    let notes = group(&r, "note");
    assert_eq!(notes.total_estimate, 3);
    let found: HashSet<String> = notes.items.iter().map(|h| h.reference.clone()).collect();
    for a in [&body, &typo, &title] {
        assert!(found.contains(&a.reference.to_string()), "{}", a.reference);
    }
    assert!(notes.items.iter().all(|h| h.score > 0.0));
    // and paged one at a time
    let (pages, _) = pages(&w, "northwind", 1).await;
    assert_eq!(pages.concat().len(), 3);
}

/// A filter and a group know the word for a kind, and not whose word it is. Two plugins that both
/// call their records a page share them, and the pages of the list hold each record once.
#[tokio::test]
async fn two_plugins_with_one_word_for_a_kind_share_its_group_and_its_pages() {
    let w = world().await;
    let mut added = Vec::new();
    for i in 0..9 {
        // Equal scores, so the order is that of the ids.
        let add = w.add_as("Roadmap page", "page", Acl::org(), |acl| {
            vec![SearchDoc::main("Roadmap page", acl)]
        });
        let record = add.await;
        if i % 2 == 0 {
            sqlx::query("UPDATE search.document SET module = 'acme_desk' WHERE entity_id = $1")
                .bind(record.id)
                .execute(w.w.env.test.admin())
                .await
                .unwrap();
        }
        added.push(record.reference.to_string());
    }
    let first = w
        .query(
            &alice_p(),
            SearchRequest {
                group: Group::Kind,
                limit: Some(2),
                ..request("roadmap")
            },
        )
        .await;
    let both = group(&first, "page");
    assert_eq!(both.total_estimate, 9);
    let mut seen: Vec<String> = both.items.iter().map(|h| h.reference.clone()).collect();
    let mut cursor = both.next_cursor.clone();
    while let Some(c) = cursor.take() {
        let next = SearchRequest {
            kinds: Some(vec!["page".into()]),
            cursor: Some(c),
            ..flat("roadmap", 2, None)
        };
        let r = w.query(&alice_p(), next).await;
        seen.extend(refs(&r));
        cursor = r.next_cursor;
    }
    let sorted = |list: &[String]| {
        let mut list = list.to_vec();
        list.sort();
        list
    };
    assert_eq!(sorted(&seen), sorted(&added));
}

#[tokio::test]
async fn a_group_cursor_continues_that_kind_without_repeats() {
    let w = world().await;
    for i in 0..7 {
        w.add_as(&format!("Roadmap note {i}"), "note", Acl::org(), |acl| {
            vec![SearchDoc::main(format!("Roadmap note {i}"), acl)]
        })
        .await;
    }
    w.add_as("Roadmap meeting", "meeting", Acl::org(), |acl| {
        vec![SearchDoc::main("Roadmap meeting", acl)]
    })
    .await;
    let first = w
        .query(
            &alice_p(),
            SearchRequest {
                group: Group::Kind,
                limit: Some(3),
                ..request("roadmap")
            },
        )
        .await;
    let notes = group(&first, "note");
    let mut seen: Vec<String> = notes.items.iter().map(|h| h.reference.clone()).collect();
    assert_eq!(seen.len(), 3);
    assert_eq!(notes.total_estimate, 7);
    let mut cursor = notes.next_cursor.clone();
    while let Some(c) = cursor.take() {
        let r = w
            .query(
                &alice_p(),
                SearchRequest {
                    kinds: Some(vec!["note".into()]),
                    cursor: Some(c),
                    ..flat("roadmap", 3, None)
                },
            )
            .await;
        seen.extend(refs(&r));
        cursor = r.next_cursor;
    }
    let unique: HashSet<_> = seen.iter().collect();
    assert_eq!((seen.len(), unique.len()), (7, 7));
    // the group cursor is bound to its kind: another kinds list is a mismatch
    let err = w
        .try_query(
            &alice_p(),
            SearchRequest {
                kinds: Some(vec!["meeting".into()]),
                cursor: notes.next_cursor.clone(),
                ..flat("roadmap", 3, None)
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err, SearchError::CursorMismatch);
}

#[tokio::test]
async fn t0_is_reused_by_every_later_page() {
    let w = world().await;
    many(&w, 9, |i| format!("Roadmap item {i}")).await;
    let alice = alice_p();
    let early = "2026-10-21T00:00:00Z";
    let late = "2027-06-01T00:00:00Z";
    // the reference scores, all computed at `early`
    let all = w
        .search
        .query(&cx_at(alice.clone(), early), flat("roadmap", 100, None))
        .await
        .unwrap();
    let want: HashMap<String, f64> = all.groups[0]
        .items
        .iter()
        .map(|h| (h.reference.clone(), h.score))
        .collect();
    let first = w
        .search
        .query(&cx_at(alice.clone(), early), flat("roadmap", 4, None))
        .await
        .unwrap();
    let cursor = first.next_cursor.clone().unwrap();
    assert_eq!(Cursor::decode(&cursor).unwrap().t0, early.parse().unwrap());
    // the next pages are asked months later; scores must not drift
    let second = w
        .search
        .query(
            &cx_at(alice.clone(), late),
            flat("roadmap", 4, Some(cursor)),
        )
        .await
        .unwrap();
    for hit in &second.groups[0].items {
        assert_eq!(
            hit.score.to_bits(),
            want[&hit.reference].to_bits(),
            "{}",
            hit.reference
        );
    }
    // a fresh query months later scores differently (recency moved)
    let fresh = w
        .search
        .query(&cx_at(alice, late), flat("roadmap", 100, None))
        .await
        .unwrap();
    assert_ne!(
        fresh.groups[0].items[0].score.to_bits(),
        want[&fresh.groups[0].items[0].reference].to_bits()
    );
    // the cursor of the second page keeps t0
    let again = Cursor::decode(&second.next_cursor.unwrap()).unwrap();
    assert_eq!(again.t0, early.parse().unwrap());
}

#[tokio::test]
async fn a_cursor_of_another_query_is_a_mismatch_and_garbage_is_invalid() {
    let w = world().await;
    many(&w, 6, |i| format!("Roadmap item {i}")).await;
    let first = w.query(&alice_p(), flat("roadmap", 2, None)).await;
    let cursor = first.next_cursor.unwrap();
    let alice = alice_p();
    for other in [
        flat("roadmaps", 2, Some(cursor.clone())),
        SearchRequest {
            kinds: Some(vec!["widget".into()]),
            ..flat("roadmap", 2, Some(cursor.clone()))
        },
    ] {
        assert_eq!(
            w.try_query(&alice, other).await.unwrap_err(),
            SearchError::CursorMismatch
        );
    }
    // limit may change between pages
    assert!(
        w.try_query(&alice, flat("roadmap", 3, Some(cursor.clone())))
            .await
            .is_ok()
    );
    for bad in ["!!!", "e30", "bm90LWpzb24"] {
        let err = w
            .try_query(&alice, flat("roadmap", 2, Some(bad.into())))
            .await
            .unwrap_err();
        assert!(
            matches!(err, SearchError::InvalidQuery { ref pointer, .. } if pointer == "/cursor"),
            "{bad}: {err:?}"
        );
    }
    // a cursor needs group=none
    let err = w
        .try_query(
            &alice,
            SearchRequest {
                group: Group::Kind,
                ..flat("roadmap", 2, Some(cursor))
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, SearchError::InvalidQuery { ref pointer, .. } if pointer == "/cursor"));
}

#[tokio::test]
async fn one_snapshot_serves_all_statements_of_a_query() {
    // The hook re-indexes an entity of the page (new doc ids) between the scoring statement
    // and the content statement. Content read by the old doc id must still be found.
    let slot: Arc<std::sync::Mutex<Option<QueryHook>>> = Arc::default();
    let hook_slot = slot.clone();
    let hooks = QueryHooks {
        before_content: Some(Arc::new(move |ids| {
            let f = hook_slot.lock().unwrap().clone();
            match f {
                Some(f) => f(ids),
                None => Box::pin(async {}),
            }
        })),
    };
    let w = world_with(hooks).await;
    let subject = w.add("Snapshot subject").await;
    w.add("Snapshot other").await;

    let provider = w.w.provider.clone();
    let indexer = w.w.env.indexer.clone();
    let id = subject.id;
    let changed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let changed_in_hook = changed.clone();
    *slot.lock().unwrap() = Some(Arc::new(move |ids: Vec<Uuid>| {
        let (provider, indexer, changed) =
            (provider.clone(), indexer.clone(), changed_in_hook.clone());
        Box::pin(async move {
            assert!(ids.contains(&id), "the subject is on the page");
            let mut fixture = provider.fixture(id);
            fixture.version += 1;
            fixture.docs = vec![SearchDoc::main(
                "Renamed afterwards",
                fixture.docs[0].acl.clone(),
            )];
            provider.put(id, fixture);
            indexer
                .index_entity(&support::system_cx(), provider.as_ref(), id)
                .await
                .unwrap();
            changed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })
    }));

    let r = w.query(&alice_p(), request("snapshot")).await;
    assert_eq!(changed.load(std::sync::atomic::Ordering::SeqCst), 1);
    let mut t = titles(&r);
    t.sort();
    assert_eq!(t, ["Snapshot other", "Snapshot subject"], "{r:?}");
    // the next query sees the new state
    *slot.lock().unwrap() = None;
    let r = w.query(&alice_p(), request("snapshot")).await;
    let mut t = titles(&r);
    t.sort();
    assert_eq!(
        t,
        ["Snapshot other"],
        "the renamed entity no longer matches 'snapshot'"
    );
}
