//! `Indexer::index_entities` (plan 2026-12-02-search-indexer-batch, Group B): a set of entities
//! of one provider is indexed in one search transaction with a constant number of statements,
//! and writes the same rows as indexing one by one (`indexer_pinned.rs`). Red until the batch
//! indexer exists.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::type_complexity)]

use crate::support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sqlx::query_scalar;
use support::pinned::{self, id};
use support::widgets::widgets_env;
use support::{Fixture, FixtureProvider, env, jobs::jobs_env, wait_for_lock_waiter};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_core::time::SystemClock;
use wrapt_privacy_api::{
    EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
};
use wrapt_search::{BackfillMode, IndexError, IndexOutcome, Providers, SearchPrivacy, run_kind};
use wrapt_search_api::{DocAcl, ProviderError, SearchDoc};

type Results = Vec<(Uuid, Result<IndexOutcome, IndexError>)>;

fn outcomes(results: Results) -> Vec<IndexOutcome> {
    results.into_iter().map(|(_, r)| r.unwrap()).collect()
}

// ---- B0 -----------------------------------------------------------------------------------

/// The scenario of `indexer_pinned.rs` through one `index_entities` call leaves the same rows.
#[tokio::test]
async fn a_batch_writes_the_pinned_rows() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    pinned::put_before(&provider);
    pinned::index_before(&e, &provider).await;
    pinned::put_after(&provider);

    let results = e
        .indexer
        .index_entities(&e.cx, provider.as_ref(), &pinned::ids())
        .await
        .unwrap();
    let answered: Vec<Uuid> = results.iter().map(|(id, _)| *id).collect();
    assert_eq!(answered, pinned::ids(), "one answer per id, in input order");
    assert_eq!(outcomes(results), pinned::expected_outcomes());
    assert_eq!(pinned::snapshot(&e).await, pinned::EXPECTED);
    e.test.close().await.unwrap();
}

#[tokio::test]
async fn a_permanent_provider_failure_does_not_stop_the_others() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    for n in 1..=3u64 {
        provider.put(id(u128::from(n)), Fixture::widget(n, &format!("W{n}")));
    }
    provider.fail_documents_at_call(2, ProviderError::Permanent("broken".into()));
    let results = e
        .indexer
        .index_entities(&e.cx, provider.as_ref(), &[id(1), id(2), id(3)])
        .await
        .unwrap();
    assert_eq!(results[0].1, Ok(IndexOutcome::Indexed(1)));
    assert!(matches!(results[1].1, Err(IndexError::Permanent(_))));
    assert_eq!(results[2].1, Ok(IndexOutcome::Indexed(1)));
    assert_eq!(e.doc_count().await, 2);
    e.test.close().await.unwrap();
}

#[tokio::test]
async fn a_retryable_failure_rolls_the_transaction_back() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    for n in 1..=3u64 {
        provider.put(id(u128::from(n)), Fixture::widget(n, &format!("W{n}")));
    }
    provider.fail_documents_at_call(3, ProviderError::Retryable("later".into()));
    let err = e
        .indexer
        .index_entities(&e.cx, provider.as_ref(), &[id(1), id(2), id(3)])
        .await
        .unwrap_err();
    assert!(matches!(err, IndexError::Retryable(_)), "{err:?}");
    assert_eq!(e.doc_count().await, 0, "nothing of the batch is kept");
    assert!(e.state_of(id(1)).await.is_none());
    // The retry indexes everything.
    let results = e
        .indexer
        .index_entities(&e.cx, provider.as_ref(), &[id(1), id(2), id(3)])
        .await
        .unwrap();
    assert!(
        results
            .iter()
            .all(|(_, r)| *r == Ok(IndexOutcome::Indexed(1)))
    );
    e.test.close().await.unwrap();
}

#[tokio::test]
async fn duplicate_ids_are_indexed_once_and_an_empty_batch_does_nothing() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    provider.put(id(1), Fixture::widget(1, "One"));
    let results = e
        .indexer
        .index_entities(&e.cx, provider.as_ref(), &[id(1), id(1)])
        .await
        .unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(provider.documents_calls.load(Ordering::SeqCst), 1);
    assert!(
        e.indexer
            .index_entities(&e.cx, provider.as_ref(), &[])
            .await
            .unwrap()
            .is_empty()
    );
    e.test.close().await.unwrap();
}

// ---- B6 -----------------------------------------------------------------------------------

/// A provider that hands out a hold (Tasks' open transaction) is read one entity per
/// transaction, so a batch never pins more than one hold (and one extra connection).
#[tokio::test]
async fn a_provider_hold_keeps_one_entity_per_transaction() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    let stats = provider.track_holds();
    for n in 1..=10u64 {
        provider.put(id(u128::from(n)), Fixture::widget(n, &format!("W{n}")));
    }
    let ids: Vec<Uuid> = (1..=10).map(id).collect();
    let results = e
        .indexer
        .index_entities(&e.cx, provider.as_ref(), &ids)
        .await
        .unwrap();
    assert!(
        results
            .iter()
            .all(|(_, r)| *r == Ok(IndexOutcome::Indexed(1)))
    );
    assert_eq!(stats.created.load(Ordering::SeqCst), 10);
    assert_eq!(
        stats.max_live.load(Ordering::SeqCst),
        1,
        "never two holds at once"
    );
    assert_eq!(stats.live(), 0, "every hold is dropped at the end");
    let batched = pinned::snapshot(&e).await;
    e.test.close().await.unwrap();

    // The rows equal those of one-by-one indexing.
    let o = env().await;
    for id in &ids {
        o.indexer
            .index_entity(&o.cx, provider.as_ref(), *id)
            .await
            .unwrap();
    }
    assert_eq!(pinned::snapshot(&o).await, batched);
    o.test.close().await.unwrap();
}

/// A hold ends a transaction early: the placeholders it inserted for the ids it did not reach
/// are removed before it commits, so an entity that then fails for good leaves no row behind
/// (the placeholder exists only inside the transaction that handles the entity).
#[tokio::test]
async fn a_hold_leaves_no_placeholder_for_the_unconsumed_ids() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    provider.track_holds();
    provider.put(id(1), Fixture::widget(1, "A"));
    provider.put(id(2), Fixture::widget(2, "B"));
    // Tx 1 reads A (a hold); tx 2 reads B and fails for good.
    provider.fail_documents_at_call(2, ProviderError::Permanent("bad".into()));
    let leaked = Arc::new(AtomicBool::new(false));
    let hooks = wrapt_search::IndexHooks {
        after_begin: Some({
            let (pool, leaked) = (e.pool().clone(), leaked.clone());
            Arc::new(move |entity| {
                let (pool, leaked) = (pool.clone(), leaked.clone());
                Box::pin(async move {
                    let row: Option<i64> = query_scalar(
                        "SELECT 1::bigint FROM search.entity_state WHERE entity_id = $1",
                    )
                    .bind(entity)
                    .fetch_optional(&pool)
                    .await
                    .unwrap();
                    if entity == id(2) && row.is_some() {
                        leaked.store(true, Ordering::SeqCst);
                    }
                })
            })
        }),
        ..Default::default()
    };
    let indexer = e.indexer.clone().with_hooks(hooks);
    let results = indexer
        .index_entities(&e.cx, provider.as_ref(), &[id(1), id(2)])
        .await
        .unwrap();
    assert_eq!(results[0].1, Ok(IndexOutcome::Indexed(1)));
    assert!(matches!(results[1].1, Err(IndexError::Permanent(_))));
    assert!(
        !leaked.load(Ordering::SeqCst),
        "B's placeholder was committed by the transaction that stopped at A's hold"
    );
    assert!(e.state_of(id(2)).await.is_none());
    e.test.close().await.unwrap();
}

// ---- B7 -----------------------------------------------------------------------------------

/// A second indexer waits for the first one's row lock (the entity is already indexed, so the
/// wait is at the lock, not at the placeholder insert) and then compares against what the first
/// committed: it answers `Unchanged` and the `doc_id`s are the first indexer's. Were the stored
/// hashes read before the wait, the second would see the old set, replace it again and change
/// the `doc_id`s.
#[tokio::test]
async fn a_waiting_indexer_keeps_the_first_writers_doc_ids() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    provider.put(id(1), Fixture::widget(1, "Old"));
    e.indexer
        .index_entity(&e.cx, provider.as_ref(), id(1))
        .await
        .unwrap();
    let old_ids = e.doc_ids(id(1)).await;
    provider.put(id(1), Fixture::widget(1, "Same").version(2));
    // The first writer holds the row lock until it is released, before it replaces the set.
    let gate = provider.gate_next_documents();
    let first = {
        let (indexer, cx, provider) = (e.indexer.clone(), e.cx.clone(), provider.clone());
        tokio::spawn(async move {
            indexer
                .index_entities(&cx, provider.as_ref(), &[id(1)])
                .await
        })
    };
    gate.reached.notified().await;
    let second = {
        let (indexer, cx, provider) = (e.indexer.clone(), e.cx.clone(), provider.clone());
        tokio::spawn(async move {
            indexer
                .index_entities(&cx, provider.as_ref(), &[id(1)])
                .await
        })
    };
    wait_for_lock_waiter(e.pool()).await;
    gate.release.notify_one();
    assert_eq!(
        outcomes(first.await.unwrap().unwrap()),
        [IndexOutcome::Indexed(1)]
    );
    assert_eq!(
        outcomes(second.await.unwrap().unwrap()),
        [IndexOutcome::Unchanged]
    );
    assert_eq!(e.doc_count().await, 1);
    let kept = e.doc_ids(id(1)).await;
    assert_ne!(kept, old_ids, "the first writer replaced the old set");
    assert_eq!(e.docs_of(id(1)).await[0].2, "Same");
    assert_eq!(e.state_of(id(1)).await.unwrap().2, 2);
    e.test.close().await.unwrap();
}

// ---- B8 -----------------------------------------------------------------------------------

/// A document Postgres refuses (a NUL in a JSON facet value passes normalization) fails only its
/// entity, which keeps its previous rows.
#[tokio::test]
async fn a_sql_invalid_document_fails_only_its_entity() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    provider.put(id(2), Fixture::widget(2, "Bad before"));
    e.indexer
        .index_entity(&e.cx, provider.as_ref(), id(2))
        .await
        .unwrap();
    let before = e.doc_ids(id(2)).await;
    for n in [1u64, 3] {
        provider.put(id(u128::from(n)), Fixture::widget(n, &format!("W{n}")));
    }
    provider.put(
        id(2),
        Fixture::widget(2, "Bad after").version(2).docs(vec![
            SearchDoc::main("Bad after", DocAcl::org()).with_facet("status", "a\0b"),
        ]),
    );
    let results = e
        .indexer
        .index_entities(&e.cx, provider.as_ref(), &[id(1), id(2), id(3)])
        .await
        .unwrap();
    assert_eq!(results[0].1, Ok(IndexOutcome::Indexed(1)));
    assert!(
        matches!(results[1].1, Err(IndexError::Permanent(_))),
        "{:?}",
        results[1]
    );
    assert_eq!(results[2].1, Ok(IndexOutcome::Indexed(1)));
    assert_eq!(
        e.doc_ids(id(2)).await,
        before,
        "the bad entity keeps its previous rows"
    );
    assert_eq!(e.docs_of(id(2)).await[0].2, "Bad before");
    assert_eq!(e.docs_of(id(1)).await[0].2, "W1");
    assert_eq!(e.docs_of(id(3)).await[0].2, "W3");
    e.test.close().await.unwrap();
}

// ---- B1, B2 -------------------------------------------------------------------------------

fn count(statements: &[String], prefix: &str) -> usize {
    statements
        .iter()
        .filter(|s| s.trim_start().starts_with(prefix))
        .count()
}

/// One batch of `n` entities numbered from `base`, the provider set up by `Kind`.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    New,
    Changed,
    Unchanged,
}

/// The statements of `index_entities` over `n` entities (the graph read included).
async fn statements_of(
    w: &support::widgets::WidgetsEnv,
    kind: Kind,
    base: u128,
    n: u128,
) -> Vec<String> {
    let e = &w.env;
    let ids: Vec<Uuid> = (base..base + n).map(id).collect();
    for i in base..base + n {
        let number = u64::try_from(i).unwrap();
        w.provider
            .put(id(i), Fixture::widget(number, &format!("W{i}")));
    }
    if kind != Kind::New {
        e.indexer
            .index_entities(&e.cx, w.provider.as_ref(), &ids)
            .await
            .unwrap();
    }
    if kind == Kind::Changed {
        for i in base..base + n {
            let number = u64::try_from(i).unwrap();
            w.provider.put(
                id(i),
                Fixture::widget(number, &format!("W{i} changed")).version(2),
            );
        }
    }
    let capture = wrapt_testkit::statements::capture();
    let results = e
        .indexer
        .index_entities(&e.cx, w.provider.as_ref(), &ids)
        .await
        .unwrap();
    let statements = capture.finish();
    let expected = match kind {
        Kind::Unchanged => IndexOutcome::Unchanged,
        _ => IndexOutcome::Indexed(1),
    };
    assert!(
        results.iter().all(|(_, r)| *r == Ok(expected)),
        "{results:?}"
    );
    statements
}

#[tokio::test]
async fn statements_per_entity() {
    let w = widgets_env().await;
    for (kind, budget, base) in [
        (Kind::New, 11, 1),
        (Kind::Changed, 11, 10),
        (Kind::Unchanged, 9, 20),
    ] {
        let statements = statements_of(&w, kind, base, 1).await;
        assert!(
            statements.len() <= budget,
            "{kind:?}: {} statements, budget {budget}: {statements:#?}",
            statements.len()
        );
    }
    w.env.test.close().await.unwrap();
}

#[tokio::test]
async fn statements_per_batch_do_not_grow() {
    let w = widgets_env().await;
    let mut base = 100u128;
    for kind in [Kind::New, Kind::Changed, Kind::Unchanged] {
        let mut counts = Vec::new();
        for n in [1u128, 10, 25] {
            let statements = statements_of(&w, kind, base, n).await;
            base += 100;
            counts.push(statements.len());
        }
        assert_eq!(
            counts[0], counts[1],
            "{kind:?}: 1 against 10 entities: {counts:?}"
        );
        assert_eq!(
            counts[0], counts[2],
            "{kind:?}: 1 against 25 entities: {counts:?}"
        );
    }
    w.env.test.close().await.unwrap();
}

// ---- B3 -----------------------------------------------------------------------------------

/// A nightly run over unchanged entities writes no document: no insert, no delete, one
/// set-based update of the documents and one of the states per chunk of 25.
#[tokio::test]
async fn an_unchanged_nightly_page_writes_no_documents() {
    let provider = FixtureProvider::widgets();
    for n in 1..=450u64 {
        provider.put(id(u128::from(n)), Fixture::widget(n, &format!("W{n}")));
    }
    let j = jobs_env(Providers::new(vec![provider.clone()]).unwrap()).await;
    let e = &j.env;
    let cancel = CancellationToken::new();
    let run = || {
        run_kind(
            &e.indexer,
            &e.cx,
            provider.as_ref(),
            "widget",
            BackfillMode::Full,
            Uuid::now_v7(),
            &cancel,
        )
    };
    run().await.unwrap();
    let mut before = Vec::new();
    for n in 1..=450u128 {
        before.push(e.doc_ids(id(n)).await);
    }

    let capture = wrapt_testkit::statements::capture();
    let outcome = run().await.unwrap();
    let statements = capture.finish();
    assert!(
        matches!(
            outcome,
            wrapt_search::KindOutcome::Completed {
                indexed: 450,
                removed: 0,
                skipped: 0
            }
        ),
        "{outcome:?}"
    );

    // Pages of 200, 200 and 50 in chunks of 25.
    let chunks = 8 + 8 + 2;
    assert_eq!(count(&statements, "INSERT INTO search.document"), 0);
    assert_eq!(count(&statements, "DELETE FROM search.document"), 0);
    assert_eq!(count(&statements, "UPDATE search.document"), chunks);
    assert_eq!(count(&statements, "UPDATE search.entity_state"), chunks);
    for n in 1..=450u128 {
        assert_eq!(
            e.doc_ids(id(n)).await,
            before[usize::try_from(n - 1).unwrap()]
        );
    }
    j.env.test.close().await.unwrap();
}

// ---- B4 -----------------------------------------------------------------------------------

/// Two batches over the same ids in opposite order finish (rows are inserted and locked in
/// ascending id order), also with first-sight ids next to an already indexed one.
#[tokio::test]
async fn overlapping_batches_do_not_deadlock() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    for round in 0..4u128 {
        let base = round * 100 + 1;
        let ids: Vec<Uuid> = (base..base + 12).map(id).collect();
        for (i, id) in ids.iter().enumerate() {
            let number = u64::try_from(base).unwrap() + u64::try_from(i).unwrap();
            provider.put(*id, Fixture::widget(number, &format!("R{round} {i}")));
        }
        if round % 2 == 1 {
            // one id is already indexed, the others are seen for the first time
            e.indexer
                .index_entity(&e.cx, provider.as_ref(), ids[5])
                .await
                .unwrap();
        }
        let mut reversed = ids.clone();
        reversed.reverse();
        let spawn = |order: Vec<Uuid>| {
            let (indexer, cx, provider) = (e.indexer.clone(), e.cx.clone(), provider.clone());
            tokio::spawn(
                async move { indexer.index_entities(&cx, provider.as_ref(), &order).await },
            )
        };
        let (a, b) = (spawn(ids.clone()), spawn(reversed));
        let both = tokio::time::timeout(Duration::from_secs(60), async { (a.await, b.await) })
            .await
            .expect("the batches finished");
        for results in [both.0.unwrap().unwrap(), both.1.unwrap().unwrap()] {
            assert_eq!(results.len(), 12);
            assert!(results.iter().all(|(_, r)| r.is_ok()));
        }
    }
    assert_eq!(e.doc_count().await, 48);
    e.test.close().await.unwrap();
}

// ---- erasure after batch indexing ---------------------------------------------------------

#[tokio::test]
async fn erasure_removes_the_rows_of_batch_indexed_entities() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    let named = |n: u64, version: i64| {
        Fixture::widget(n, "Maya Vale").version(version).docs(vec![
            SearchDoc::main("Maya Vale", DocAcl::org()).with_body("maya.vale@wrapt.example"),
        ])
    };
    let ids: Vec<Uuid> = (1..=4).map(id).collect();
    for n in 1..=4u64 {
        provider.put(id(u128::from(n)), named(n, 1));
    }
    e.indexer
        .index_entities(&e.cx, provider.as_ref(), &ids)
        .await
        .unwrap();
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
    let leaks: i64 = query_scalar(
        "SELECT count(*) FROM search.document WHERE title ILIKE '%maya%' OR body ILIKE '%maya%'",
    )
    .fetch_one(e.pool())
    .await
    .unwrap();
    assert_eq!(leaks, 0);
    e.test.close().await.unwrap();
}
