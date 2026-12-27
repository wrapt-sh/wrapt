//! `Providers` and `Indexer::index_entity` (plan T3.1, D7).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::type_complexity)]

use crate::support;

use std::sync::Arc;

use serde_json::json;
use sqlx::{query, query_as, query_scalar};
use support::{Fixture, FixtureProvider, env, wait_for_lock_waiter};
use uuid::Uuid;
use wrapt_search::{IndexError, IndexOutcome, Providers};
use wrapt_search_api::{Anchor, DocAcl, Lang, Part, ProviderError, SearchDoc, SearchProvider};

// ---------------------------------------------------------------- Providers

#[test]
fn providers_map_prefixes_kinds_and_triggers() {
    let widgets = FixtureProvider::widgets();
    let notes = FixtureProvider::new(
        "notes",
        &["note", "folder"],
        &["N", "NF"],
        &["notes.note.edited"],
    );
    let providers = Providers::new(vec![widgets, notes]).unwrap();
    assert_eq!(providers.by_prefix("WG").unwrap().module(), "widgets");
    assert_eq!(providers.by_prefix("NF").unwrap().module(), "notes");
    assert_eq!(providers.by_kind("folder").unwrap().module(), "notes");
    assert!(providers.by_prefix("ZZ").is_none() && providers.by_kind("zzz").is_none());
    assert_eq!(providers.kinds(), ["folder", "note", "widget"]);
    assert_eq!(
        providers.trigger_types(),
        [
            "notes.note.edited",
            support::WIDGET_CREATED,
            support::WIDGET_DELETED,
            support::WIDGET_UPDATED
        ]
    );
    assert_eq!(
        providers.triggered_by("notes.note.edited")[0].module(),
        "notes"
    );
    assert!(providers.triggered_by("nope").is_empty());
    let r: wrapt_core::refs::Ref = "N-5".parse().unwrap();
    assert_eq!(providers.for_ref(&r).unwrap().module(), "notes");
    let external: wrapt_core::refs::Ref = "gx:abc".parse().unwrap();
    assert!(providers.for_ref(&external).is_none());
    assert!(!providers.is_empty() && Providers::empty().is_empty());
    let clone = providers.clone();
    assert_eq!(clone.kinds(), providers.kinds());
}

#[test]
fn two_providers_for_one_prefix_or_kind_are_refused_naming_both_modules() {
    let a = FixtureProvider::new("alpha", &["thing"], &["AA"], &[]);
    let b = FixtureProvider::new("beta", &["other"], &["AA"], &[]);
    let err = Providers::new(vec![a, b]).unwrap_err();
    assert_eq!(
        (err.what, err.value.as_str(), err.first, err.second),
        ("prefix", "AA", "alpha", "beta")
    );
    assert!(err.to_string().contains("alpha") && err.to_string().contains("beta"));

    let a = FixtureProvider::new("alpha", &["thing"], &["AA"], &[]);
    let b = FixtureProvider::new("beta", &["thing"], &["BB"], &[]);
    let err = Providers::new(vec![a, b]).unwrap_err();
    assert_eq!(
        (err.what, err.value.as_str(), err.first, err.second),
        ("kind", "thing", "alpha", "beta")
    );
}

// ---------------------------------------------------------------- Indexer

fn rich_doc() -> SearchDoc {
    SearchDoc::main("Northwind pilot", DocAcl::org())
        .with_subtitle("Oct 16")
        .with_body("Reviewers want the roadmap")
        .with_keywords(["legacy-77", "wg-9"])
        .with_facet("status", "open")
        .with_facet("points", 3)
        .with_lang(Lang::English)
}

#[tokio::test]
async fn a_new_entity_is_inserted_with_its_state() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    let id = Uuid::now_v7();
    provider.put(
        id,
        Fixture::widget(1, "x").version(4).docs(vec![rich_doc()]),
    );

    let outcome = e
        .indexer
        .index_entity(&e.cx, provider.as_ref(), id)
        .await
        .unwrap();
    assert_eq!(outcome, IndexOutcome::Indexed(1));

    let row: (
        String,
        String,
        String,
        String,
        String,
        Option<String>,
        String,
        Vec<String>,
        String,
        serde_json::Value,
        String,
        String,
        i64,
    ) = query_as(
        "SELECT ref, module, kind, part, title, subtitle, body, keywords, keyword_text, facets, \
               lang::text, visibility, source_version FROM search.document WHERE entity_id = $1",
    )
    .bind(id)
    .fetch_one(e.pool())
    .await
    .unwrap();
    assert_eq!(row.0, "WG-1");
    assert_eq!(
        (row.1.as_str(), row.2.as_str(), row.3.as_str()),
        ("widgets", "widget", "main")
    );
    assert_eq!(row.4, "Northwind pilot");
    assert_eq!(row.5.as_deref(), Some("Oct 16"));
    assert_eq!(row.6, "Reviewers want the roadmap");
    assert_eq!(row.7, ["LEGACY-77", "WG-9"]);
    assert_eq!(row.8, "LEGACY-77 WG-9");
    assert_eq!(row.9, json!({"status": "open", "points": 3}));
    assert_eq!(row.10, "search.english");
    assert_eq!((row.11.as_str(), row.12), ("org", 4));
    assert_eq!(
        e.state_of(id).await,
        Some(("WG-1".into(), "widget".into(), 4))
    );
    // The weights are in the stored vector: keywords and title A, body C.
    let tsv: String = query_scalar("SELECT tsv::text FROM search.document WHERE entity_id = $1")
        .bind(id)
        .fetch_one(e.pool())
        .await
        .unwrap();
    assert!(tsv.contains("'northwind':1A") && tsv.contains("C"), "{tsv}");
    e.test.close().await.unwrap();
}

#[tokio::test]
async fn acl_columns_are_stored() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    let (id, alice, bob) = (Uuid::now_v7(), Uuid::from_u128(11), Uuid::from_u128(10));
    let acl = DocAcl::restricted(vec![alice, bob, alice])
        .with_data_class(wrapt_core::principal::DataClass::CrmPii);
    provider.put(
        id,
        Fixture::widget(1, "x").docs(vec![
            SearchDoc::main("Secret", acl).with_affinity(vec![bob]),
        ]),
    );
    e.indexer
        .index_entity(&e.cx, provider.as_ref(), id)
        .await
        .unwrap();
    let (visibility, principals, classes, affinity): (String, Vec<Uuid>, Vec<String>, Vec<Uuid>) = query_as(
        "SELECT visibility, acl_principals, data_classes, affinity FROM search.document WHERE entity_id = $1",
    )
    .bind(id)
    .fetch_one(e.pool())
    .await
    .unwrap();
    assert_eq!(visibility, "restricted");
    assert_eq!(principals, [bob, alice]);
    assert_eq!(classes, ["crm.pii"]);
    assert_eq!(affinity, [bob]);
    e.test.close().await.unwrap();
}

#[tokio::test]
async fn a_changed_set_replaces_every_row_with_new_ids() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    let id = Uuid::now_v7();
    provider.put(
        id,
        Fixture::widget(1, "One").docs(vec![
            SearchDoc::main("One", DocAcl::org()),
            SearchDoc::main("Topic A", DocAcl::org())
                .with_part(Part::Topic, Some(Anchor::Topic { t_ms: 1000 })),
        ]),
    );
    assert_eq!(
        e.indexer
            .index_entity(&e.cx, provider.as_ref(), id)
            .await
            .unwrap(),
        IndexOutcome::Indexed(2)
    );
    let before = e.doc_ids(id).await;
    assert_eq!(before.len(), 2);
    let anchor: serde_json::Value =
        query_scalar("SELECT anchor FROM search.document WHERE part = 'topic'")
            .fetch_one(e.pool())
            .await
            .unwrap();
    assert_eq!(anchor, json!({"type": "topic", "t_ms": 1000}));

    provider.put(
        id,
        Fixture::widget(1, "One")
            .version(2)
            .docs(vec![SearchDoc::main("One renamed", DocAcl::org())]),
    );
    assert_eq!(
        e.indexer
            .index_entity(&e.cx, provider.as_ref(), id)
            .await
            .unwrap(),
        IndexOutcome::Indexed(1)
    );
    let after = e.docs_of(id).await;
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].2, "One renamed");
    assert!(!before.contains(&after[0].0));
    assert_eq!(e.state_of(id).await.unwrap().2, 2);
    e.test.close().await.unwrap();
}

#[tokio::test]
async fn an_unchanged_reindex_keeps_every_doc_id() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    let id = Uuid::now_v7();
    provider.put(
        id,
        Fixture::widget(1, "One").docs(vec![
            rich_doc(),
            SearchDoc::main("Topic A", DocAcl::org())
                .with_part(Part::Topic, Some(Anchor::Topic { t_ms: 1000 })),
            SearchDoc::main("Topic A", DocAcl::org())
                .with_part(Part::Topic, Some(Anchor::Topic { t_ms: 2000 })),
        ]),
    );
    e.indexer
        .index_entity(&e.cx, provider.as_ref(), id)
        .await
        .unwrap();
    let before = e.doc_ids(id).await;
    assert_eq!(before.len(), 3);
    let t1 = e.indexed_at(id).await;

    for _ in 0..2 {
        assert_eq!(
            e.indexer
                .index_entity(&e.cx, provider.as_ref(), id)
                .await
                .unwrap(),
            IndexOutcome::Unchanged
        );
        assert_eq!(e.doc_ids(id).await, before);
    }
    assert!(
        e.indexed_at(id).await > t1,
        "the state row records the check"
    );

    // A version bump without a content change keeps the rows and records the new version.
    let mut fixture = provider.fixture(id);
    fixture.version = 9;
    provider.put(id, fixture);
    assert_eq!(
        e.indexer
            .index_entity(&e.cx, provider.as_ref(), id)
            .await
            .unwrap(),
        IndexOutcome::Unchanged
    );
    assert_eq!(e.doc_ids(id).await, before);
    let versions: Vec<i64> = query_scalar("SELECT DISTINCT source_version FROM search.document")
        .fetch_all(e.pool())
        .await
        .unwrap();
    assert_eq!(versions, [9]);
    assert_eq!(e.state_of(id).await.unwrap().2, 9);
    e.test.close().await.unwrap();
}

#[tokio::test]
async fn none_deletes_the_documents_and_keeps_the_tombstone() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    let id = Uuid::now_v7();
    provider.put(id, Fixture::widget(1, "One").version(3));
    e.indexer
        .index_entity(&e.cx, provider.as_ref(), id)
        .await
        .unwrap();
    assert_eq!(e.doc_count().await, 1);

    provider.remove(id);
    assert_eq!(
        e.indexer
            .index_entity(&e.cx, provider.as_ref(), id)
            .await
            .unwrap(),
        IndexOutcome::Deleted
    );
    assert_eq!(e.doc_count().await, 0);
    assert_eq!(
        e.state_of(id).await,
        Some(("WG-1".into(), "widget".into(), 3)),
        "the tombstone keeps ref, kind and version"
    );

    // An entity never seen before and gone: a placeholder tombstone, no documents.
    let unknown = Uuid::now_v7();
    assert_eq!(
        e.indexer
            .index_entity(&e.cx, provider.as_ref(), unknown)
            .await
            .unwrap(),
        IndexOutcome::Deleted
    );
    assert!(e.state_of(unknown).await.is_some());

    // An empty set is a delete too, and the entity can come back.
    provider.put(id, Fixture::widget(1, "One").version(4));
    assert_eq!(
        e.indexer
            .index_entity(&e.cx, provider.as_ref(), id)
            .await
            .unwrap(),
        IndexOutcome::Indexed(1)
    );
    provider.put(id, Fixture::widget(1, "One").version(5).docs(vec![]));
    assert_eq!(
        e.indexer
            .index_entity(&e.cx, provider.as_ref(), id)
            .await
            .unwrap(),
        IndexOutcome::Deleted
    );
    assert_eq!(e.doc_count().await, 0);
    e.test.close().await.unwrap();
}

#[tokio::test]
async fn a_stale_version_is_ignored() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    let id = Uuid::now_v7();
    provider.put(id, Fixture::widget(1, "Newer").version(5));
    e.indexer
        .index_entity(&e.cx, provider.as_ref(), id)
        .await
        .unwrap();
    let ids = e.doc_ids(id).await;

    provider.put(id, Fixture::widget(1, "Older").version(3));
    assert_eq!(
        e.indexer
            .index_entity(&e.cx, provider.as_ref(), id)
            .await
            .unwrap(),
        IndexOutcome::Stale
    );
    assert_eq!(e.docs_of(id).await[0].2, "Newer");
    assert_eq!(e.doc_ids(id).await, ids);
    assert_eq!(e.state_of(id).await.unwrap().2, 5);
    e.test.close().await.unwrap();
}

#[tokio::test]
async fn limits_and_facet_types_are_enforced_in_the_stored_rows() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    let id = Uuid::now_v7();
    let many_keywords: Vec<String> = (0..80).map(|i| format!("alias-{i}")).collect();
    provider.put(
        id,
        Fixture::widget(1, "x").docs(vec![
            SearchDoc::main("t\u{e000}it\u{e001}le\0", DocAcl::org())
                .with_subtitle("s".repeat(300))
                .with_body("\u{e9}".repeat(40_000))
                .with_keywords(many_keywords)
                .with_facet("status", "open")
                .with_facet("points", 2.5)
                .with_facet("done", true)
                .with_facet("nested", json!({"a": 1}))
                .with_facet("list", json!(["a"]))
                .with_facet("nothing", serde_json::Value::Null)
                .with_facet("huge", "x".repeat(2000)),
        ]),
    );
    e.indexer
        .index_entity(&e.cx, provider.as_ref(), id)
        .await
        .unwrap();
    let (title, sub_len, body_bytes, keywords, facets): (String, i32, i32, i32, serde_json::Value) = query_as(
        "SELECT title, char_length(subtitle), octet_length(body), cardinality(keywords), facets \
         FROM search.document WHERE entity_id = $1",
    )
    .bind(id)
    .fetch_one(e.pool())
    .await
    .unwrap();
    assert_eq!(title, "title");
    assert_eq!((sub_len, body_bytes, keywords), (200, 32 * 1024, 50));
    assert_eq!(
        facets,
        json!({"status": "open", "points": 2.5, "done": true})
    );

    let long_title = "t".repeat(700);
    provider.put(
        id,
        Fixture::widget(1, "x")
            .version(2)
            .docs(vec![SearchDoc::main(long_title, DocAcl::org())]),
    );
    e.indexer
        .index_entity(&e.cx, provider.as_ref(), id)
        .await
        .unwrap();
    let chars: i32 =
        query_scalar("SELECT char_length(title) FROM search.document WHERE entity_id = $1")
            .bind(id)
            .fetch_one(e.pool())
            .await
            .unwrap();
    assert_eq!(chars, 500);
    e.test.close().await.unwrap();
}

#[tokio::test]
async fn too_many_documents_is_a_permanent_error_and_changes_nothing() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    let id = Uuid::now_v7();
    provider.put(id, Fixture::widget(1, "Kept"));
    e.indexer
        .index_entity(&e.cx, provider.as_ref(), id)
        .await
        .unwrap();
    let docs = (0..201)
        .map(|i| SearchDoc::main(format!("d{i}"), DocAcl::org()))
        .collect();
    provider.put(id, Fixture::widget(1, "x").version(2).docs(docs));
    let err = e
        .indexer
        .index_entity(&e.cx, provider.as_ref(), id)
        .await
        .unwrap_err();
    assert!(matches!(err, IndexError::Permanent(_)), "{err:?}");
    assert_eq!(e.docs_of(id).await.len(), 1);
    e.test.close().await.unwrap();
}

#[tokio::test]
async fn provider_errors_map_and_leave_the_index_alone() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    let id = Uuid::now_v7();
    provider.put(id, Fixture::widget(1, "Kept"));
    e.indexer
        .index_entity(&e.cx, provider.as_ref(), id)
        .await
        .unwrap();
    let before = e.doc_ids(id).await;

    provider.fail_next_documents(ProviderError::Retryable("timeout".into()));
    let err = e
        .indexer
        .index_entity(&e.cx, provider.as_ref(), id)
        .await
        .unwrap_err();
    assert!(matches!(err, IndexError::Retryable(_)), "{err:?}");
    provider.fail_next_documents(ProviderError::Permanent("bad".into()));
    let err = e
        .indexer
        .index_entity(&e.cx, provider.as_ref(), id)
        .await
        .unwrap_err();
    assert!(matches!(err, IndexError::Permanent(_)), "{err:?}");
    assert_eq!(e.doc_ids(id).await, before);
    e.test.close().await.unwrap();
}

#[tokio::test]
async fn checked_at_never_decreases() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    let id = Uuid::now_v7();
    provider.put(id, Fixture::widget(1, "One"));
    e.indexer
        .index_entity(&e.cx, provider.as_ref(), id)
        .await
        .unwrap();
    query("UPDATE search.entity_state SET checked_at = now() + interval '1 hour' WHERE entity_id = $1")
        .bind(id)
        .execute(e.pool())
        .await
        .unwrap();
    let future: wrapt_core::Timestamp =
        query_scalar("SELECT checked_at FROM search.entity_state WHERE entity_id = $1")
            .bind(id)
            .fetch_one(e.pool())
            .await
            .unwrap();
    e.indexer
        .index_entity(&e.cx, provider.as_ref(), id)
        .await
        .unwrap();
    provider.remove(id);
    e.indexer
        .index_entity(&e.cx, provider.as_ref(), id)
        .await
        .unwrap();
    let checked: wrapt_core::Timestamp =
        query_scalar("SELECT checked_at FROM search.entity_state WHERE entity_id = $1")
            .bind(id)
            .fetch_one(e.pool())
            .await
            .unwrap();
    assert_eq!(checked, future);
    e.test.close().await.unwrap();
}

#[tokio::test]
async fn two_concurrent_indexers_of_one_entity_end_with_the_newer_set() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    let id = Uuid::now_v7();
    provider.put(id, Fixture::widget(1, "Version one").version(1));
    // The first indexer reads version 1 and is held before it can write.
    let gate = provider.gate_next_documents();
    let first = {
        let (indexer, cx, provider) = (e.indexer.clone(), e.cx.clone(), provider.clone());
        tokio::spawn(async move { indexer.index_entity(&cx, provider.as_ref(), id).await })
    };
    gate.reached.notified().await;
    // The entity changes; a second indexer starts and must wait for the first one's commit.
    provider.put(id, Fixture::widget(1, "Version two").version(2));
    let second = {
        let (indexer, cx, provider) = (e.indexer.clone(), e.cx.clone(), provider.clone());
        tokio::spawn(async move { indexer.index_entity(&cx, provider.as_ref(), id).await })
    };
    wait_for_lock_waiter(e.pool()).await;
    assert_eq!(
        provider
            .documents_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the second reads only after the first committed"
    );
    gate.release.notify_one();
    assert_eq!(first.await.unwrap().unwrap(), IndexOutcome::Indexed(1));
    assert_eq!(second.await.unwrap().unwrap(), IndexOutcome::Indexed(1));
    assert_eq!(e.docs_of(id).await[0].2, "Version two");
    assert_eq!(e.state_of(id).await.unwrap().2, 2);
    e.test.close().await.unwrap();
}

#[allow(dead_code)]
fn _providers_are_object_safe(p: Arc<dyn SearchProvider>) -> Arc<dyn SearchProvider> {
    p
}
