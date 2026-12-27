//! Pins the rows the indexer writes (plan 2026-12-02-search-indexer-batch, Group A). Every test
//! here uses `index_entity` only and is green on the code before the batch rewrite.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::type_complexity)]

use crate::support;

use std::sync::Arc;

use sqlx::{query, query_scalar};
use support::pinned::{self, id};
use support::{Fixture, FixtureProvider, env};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_core::time::SystemClock;
use wrapt_privacy_api::{
    EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
};
use wrapt_search::{BackfillMode, Providers, SearchPrivacy, run_kind};
use wrapt_search_api::{DocAcl, SearchDoc};

/// A1: a mixed set (new, changed, unchanged, gone, empty, stale, restricted, multi-part, a bump
/// of the version only, an unknown id) indexed one by one leaves the pinned rows.
#[tokio::test]
async fn the_rows_written_one_by_one_are_pinned() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    pinned::put_before(&provider);
    pinned::index_before(&e, &provider).await;
    pinned::put_after(&provider);

    let mut outcomes = Vec::new();
    for id in pinned::ids() {
        outcomes.push(
            e.indexer
                .index_entity(&e.cx, provider.as_ref(), id)
                .await
                .unwrap(),
        );
    }
    assert_eq!(outcomes, pinned::expected_outcomes());
    let snapshot = pinned::snapshot(&e).await;
    assert_eq!(snapshot, pinned::EXPECTED);
    e.test.close().await.unwrap();
}

/// A4: the nightly full run puts damaged rows back and keeps the healthy ones.
#[tokio::test]
async fn a_drifted_row_is_repaired_by_the_nightly_run() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    for n in 1..=6u64 {
        provider.put(
            id(u128::from(n)),
            Fixture::widget(n, &format!("Widget {n}")),
        );
    }
    let run = |mode| {
        let (e, provider) = (&e, provider.clone());
        async move {
            run_kind(
                &e.indexer,
                &e.cx,
                provider.as_ref(),
                "widget",
                mode,
                Uuid::now_v7(),
                &CancellationToken::new(),
            )
            .await
            .unwrap()
        }
    };
    run(BackfillMode::Full).await;
    assert_eq!(e.doc_count().await, 6);
    let kept: Vec<Vec<Uuid>> = {
        let mut v = Vec::new();
        for n in 1..=6u128 {
            v.push(e.doc_ids(id(n)).await);
        }
        v
    };

    // Damage: documents of 1 gone, body and hash of 2 changed, version of 3 changed, and a
    // leftover document of an entity the provider does not list, with an old state row.
    query("DELETE FROM search.document WHERE entity_id = $1")
        .bind(id(1))
        .execute(e.pool())
        .await
        .unwrap();
    query(
        "UPDATE search.document SET title = 'tampered', doc_sha256 = '\\x00' WHERE entity_id = $1",
    )
    .bind(id(2))
    .execute(e.pool())
    .await
    .unwrap();
    query("UPDATE search.entity_state SET source_version = 0 WHERE entity_id = $1")
        .bind(id(3))
        .execute(e.pool())
        .await
        .unwrap();
    let leftover = id(99);
    let mut ghost = Fixture::widget(99, "Ghost");
    ghost.version = 1;
    provider.put(leftover, ghost);
    e.indexer
        .index_entity(&e.cx, provider.as_ref(), leftover)
        .await
        .unwrap();
    provider.remove(leftover);
    query("UPDATE search.entity_state SET checked_at = checked_at - interval '2 days' WHERE entity_id = $1")
        .bind(leftover)
        .execute(e.pool())
        .await
        .unwrap();
    assert_eq!(e.doc_ids(leftover).await.len(), 1);

    run(BackfillMode::Full).await;

    for n in 1..=2u128 {
        let docs = e.docs_of(id(n)).await;
        assert_eq!(docs.len(), 1);
        assert_eq!(
            docs[0].2,
            format!("Widget {n}"),
            "restored to the provider's state"
        );
    }
    assert_eq!(
        e.state_of(id(3)).await.unwrap().2,
        1,
        "the stored version is the provider's again"
    );
    for n in 4..=6u128 {
        assert_eq!(
            e.doc_ids(id(n)).await,
            kept[usize::try_from(n - 1).unwrap()],
            "untouched rows keep their doc ids"
        );
    }
    assert_eq!(
        e.doc_ids(id(3)).await,
        kept[2],
        "a version drift alone keeps the documents"
    );
    assert!(e.docs_of(leftover).await.is_empty());
    assert!(e.state_of(leftover).await.is_none());
    assert_eq!(e.doc_count().await, 6);
    e.test.close().await.unwrap();
}

/// A5: the privacy handler's erasure redacts several re-indexed entities and deletes the
/// documents of a gone one (`privacy.rs` has the single-entity cases).
#[tokio::test]
async fn erasure_removes_index_rows() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    let named = |n: u64, version: i64| {
        Fixture::widget(n, "Maya Vale").version(version).docs(vec![
            SearchDoc::main("Maya Vale", DocAcl::org()).with_body("maya.vale@wrapt.example"),
        ])
    };
    for n in 1..=4u64 {
        provider.put(id(u128::from(n)), named(n, 1));
        e.indexer
            .index_entity(&e.cx, provider.as_ref(), id(u128::from(n)))
            .await
            .unwrap();
    }
    for n in 1..=3u64 {
        provider.put(
            id(u128::from(n)),
            Fixture::widget(n, "[erased]")
                .version(2)
                .docs(vec![SearchDoc::main("[erased]", DocAcl::org())]),
        );
    }
    provider.remove(id(4));
    let mut subject = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    subject.emails = vec!["maya.vale@wrapt.example".to_owned()];
    subject.names = vec!["Maya Vale".to_owned()];
    let handler = SearchPrivacy::new(
        e.indexer.clone(),
        Providers::new(vec![provider.clone()]).unwrap(),
    );
    let cx = PrivacyCtx::system("search", Arc::new(SystemClock), LegalHolds::empty(), None);
    let report = handler
        .erase(&cx, &subject, EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(report.total_changed(), 4);
    assert_eq!(e.doc_count().await, 3);
    let leaks: i64 = query_scalar(
        "SELECT count(*) FROM search.document WHERE title ILIKE '%maya%' OR body ILIKE '%maya%'",
    )
    .fetch_one(e.pool())
    .await
    .unwrap();
    assert_eq!(leaks, 0);
    e.test.close().await.unwrap();
}
