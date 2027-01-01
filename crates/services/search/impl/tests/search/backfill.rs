//! `backfill_job` and its schedules (plan T3.3, D8).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::type_complexity)]

use crate::support;

use std::sync::Arc;

use futures_core::future::BoxFuture;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::Notify;

use serde_json::json;
use sqlx::{PgPool, query, query_as, query_scalar};
use support::jobs::jobs_env;
use support::{Fixture, FixtureProvider, env, wait_for_lock_waiter};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_jobs::{Misfire, Overlap};
use wrapt_search::Hook;
use wrapt_search::{
    BackfillMode, KindOutcome, Providers, backfill_job, backfill_missing_schedule,
    backfill_nightly_schedule, run_kind,
};
use wrapt_search_api::ProviderError;

fn id(n: u128) -> Uuid {
    Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0000 + n)
}

/// Puts `count` widgets with ascending ids starting at `first`.
fn seed(provider: &FixtureProvider, first: u128, count: u128) {
    for n in first..first + count {
        provider.put(
            id(n),
            Fixture::widget(u64::try_from(n).unwrap(), &format!("Widget {n}")),
        );
    }
}

async fn backfill_row(pool: &PgPool, kind: &str) -> (Option<Uuid>, Option<Uuid>, bool, bool) {
    query_as(
        "SELECT run_id, after_id, completed_at IS NOT NULL, lease_until IS NOT NULL \
         FROM search.backfill WHERE kind = $1",
    )
    .bind(kind)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn states(pool: &PgPool) -> i64 {
    query_scalar("SELECT count(*) FROM search.entity_state WHERE kind = 'widget'")
        .fetch_one(pool)
        .await
        .unwrap()
}

fn token() -> CancellationToken {
    CancellationToken::new()
}

// ---------------------------------------------------------------- the registration

#[test]
fn the_job_and_the_schedules_are_as_specified() {
    let (spec, _handler) = backfill_job(Providers::empty());
    assert_eq!(
        (
            spec.kind,
            spec.queue,
            spec.max_attempts,
            spec.timeout,
            spec.critical
        ),
        (
            "search.backfill",
            "bulk",
            5,
            Duration::from_secs(1800),
            false
        )
    );
    for (s, name, cron, args) in [
        (
            backfill_missing_schedule(),
            "search.backfill.missing",
            "*/5 * * * *",
            json!({"mode": "missing"}),
        ),
        (
            backfill_nightly_schedule(),
            "search.backfill.nightly",
            "37 2 * * *",
            json!({"mode": "full"}),
        ),
    ] {
        assert_eq!(
            (s.name, s.cron, s.timezone, s.kind),
            (name, cron, "UTC", "search.backfill")
        );
        assert_eq!(s.args, args);
        assert_eq!(
            (s.queue, s.misfire, s.overlap),
            (Some("bulk"), Misfire::RunOnce, Overlap::Skip)
        );
    }
}

// ---------------------------------------------------------------- through the job runner

#[tokio::test]
async fn a_full_run_indexes_450_entities_over_three_pages() {
    let provider = FixtureProvider::widgets();
    seed(&provider, 1, 450);
    let j = jobs_env(Providers::new(vec![provider.clone()]).unwrap()).await;
    let report = j.run_mode("full").await;
    assert_eq!(report.completed, 1, "{report:?}");
    assert_eq!(j.env.doc_count().await, 450);
    assert_eq!(states(j.env.pool()).await, 450);
    // Three pages of 200, 200 and 50, then the empty page that ends the run.
    assert_eq!(provider.list_calls.load(Ordering::SeqCst), 4);
    assert_eq!(provider.documents_calls.load(Ordering::SeqCst), 450);
    assert_eq!(
        backfill_row(j.env.pool(), "widget").await,
        (None, None, true, false)
    );
    j.env.test.close().await.unwrap();
}

#[tokio::test]
async fn entities_the_provider_no_longer_lists_are_removed_by_a_full_run() {
    let provider = FixtureProvider::widgets();
    seed(&provider, 1, 10);
    let j = jobs_env(Providers::new(vec![provider.clone()]).unwrap()).await;
    j.run_mode("full").await;
    assert_eq!(j.env.doc_count().await, 10);

    for n in [3, 4, 9] {
        provider.remove(id(n));
    }
    let report = j.run_mode("full").await;
    assert_eq!(report.completed, 1);
    assert_eq!(j.env.doc_count().await, 7);
    assert_eq!(states(j.env.pool()).await, 7, "their state rows go too");
    for n in [3, 4, 9] {
        assert!(j.env.docs_of(id(n)).await.is_empty());
        assert!(j.env.state_of(id(n)).await.is_none());
    }
    assert!(!j.env.docs_of(id(1)).await.is_empty());
    j.env.test.close().await.unwrap();
}

#[tokio::test]
async fn a_missing_run_skips_completed_kinds_and_picks_up_a_new_one() {
    let widgets = FixtureProvider::widgets();
    seed(&widgets, 1, 5);
    let mut j = jobs_env(Providers::new(vec![widgets.clone()]).unwrap()).await;
    j.run_mode("missing").await;
    assert_eq!(j.env.doc_count().await, 5);
    let lists = widgets.list_calls.load(Ordering::SeqCst);
    assert_eq!(lists, 2);

    // Nothing to do: the completed kind is not listed again.
    j.run_mode("missing").await;
    assert_eq!(widgets.list_calls.load(Ordering::SeqCst), lists);

    // A new provider (a later deploy) is indexed; the old kind still is not touched. The job's
    // registry is built over both providers.
    let gadgets = FixtureProvider::new("gadgets", &["gadget"], &["GD"], &[]);
    for n in 1..=3u128 {
        let mut f = Fixture::widget(u64::try_from(n).unwrap(), &format!("Gadget {n}"));
        f.reference = format!("GD-{n}").parse().unwrap();
        f.kind = "gadget".to_owned();
        gadgets.put(id(1000 + n), f);
    }
    let both = Providers::new(vec![widgets.clone(), gadgets.clone()]).unwrap();
    j.reregister(both).await;
    j.run_mode("missing").await;
    assert_eq!(j.env.doc_count().await, 8);
    assert_eq!(
        widgets.list_calls.load(Ordering::SeqCst),
        lists,
        "the completed kind was skipped"
    );
    assert_eq!(gadgets.list_calls.load(Ordering::SeqCst), 2);
    j.env.test.close().await.unwrap();
}

// ---------------------------------------------------------------- the run function, driven directly

fn hook(notify: Arc<Notify>, wait: Arc<Notify>) -> Hook {
    Arc::new(move |_entity| -> BoxFuture<'static, ()> {
        let (notify, wait) = (notify.clone(), wait.clone());
        Box::pin(async move {
            notify.notify_one();
            wait.notified().await;
        })
    })
}

#[tokio::test]
async fn a_failed_run_resumes_from_its_cursor() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    seed(&provider, 1, 450);
    provider.fail_list_at_call(2);
    let run = Uuid::now_v7();

    let err = run_kind(
        &e.indexer,
        &e.cx,
        provider.as_ref(),
        "widget",
        BackfillMode::Full,
        run,
        &token(),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, wrapt_search::IndexError::Retryable(_)),
        "{err:?}"
    );
    assert_eq!(e.doc_count().await, 200);
    assert_eq!(
        backfill_row(e.pool(), "widget").await,
        (Some(run), Some(id(200)), false, true),
        "the cursor is the last id of the first page"
    );

    let outcome = run_kind(
        &e.indexer,
        &e.cx,
        provider.as_ref(),
        "widget",
        BackfillMode::Full,
        run,
        &token(),
    )
    .await
    .unwrap();
    assert_eq!(
        outcome,
        KindOutcome::Completed {
            indexed: 250,
            removed: 0,
            skipped: 0
        }
    );
    assert_eq!(e.doc_count().await, 450);
    assert_eq!(
        provider.documents_calls.load(Ordering::SeqCst),
        450,
        "the first page was not read again"
    );
    assert_eq!(
        backfill_row(e.pool(), "widget").await,
        (None, None, true, false)
    );
    e.test.close().await.unwrap();
}

#[tokio::test]
async fn a_second_run_is_refused_while_the_lease_is_live_and_takes_over_after_it_expires() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    seed(&provider, 1, 450);
    provider.fail_list_at_call(2);
    let (a, b, c) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let run = |run: Uuid| {
        let (indexer, cx, provider) = (e.indexer.clone(), e.cx.clone(), provider.clone());
        async move {
            run_kind(
                &indexer,
                &cx,
                provider.as_ref(),
                "widget",
                BackfillMode::Full,
                run,
                &token(),
            )
            .await
        }
    };
    // Run A indexes one page and stops with its lease live.
    run(a).await.unwrap_err();
    assert_eq!(backfill_row(e.pool(), "widget").await.0, Some(a));

    assert_eq!(run(b).await.unwrap(), KindOutcome::Busy);
    assert_eq!(
        backfill_row(e.pool(), "widget").await,
        (Some(a), Some(id(200)), false, true)
    );
    assert_eq!(e.doc_count().await, 200, "the refused run indexed nothing");

    query("UPDATE search.backfill SET lease_until = now() - interval '1 second'")
        .execute(e.pool())
        .await
        .unwrap();
    assert_eq!(
        run(c).await.unwrap(),
        KindOutcome::Completed {
            indexed: 250,
            removed: 0,
            skipped: 0
        },
        "the takeover resumes from run A's cursor"
    );
    assert_eq!(e.doc_count().await, 450);
    e.test.close().await.unwrap();
}

#[tokio::test]
async fn the_loser_of_a_takeover_changes_nothing() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    seed(&provider, 1, 450);
    let gate = provider.gate_list_call(2);
    let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
    let loser = {
        let (indexer, cx, provider) = (e.indexer.clone(), e.cx.clone(), provider.clone());
        tokio::spawn(async move {
            run_kind(
                &indexer,
                &cx,
                provider.as_ref(),
                "widget",
                BackfillMode::Full,
                a,
                &token(),
            )
            .await
        })
    };
    gate.reached.notified().await;
    assert_eq!(backfill_row(e.pool(), "widget").await.0, Some(a));
    query("UPDATE search.backfill SET lease_until = now() - interval '1 second'")
        .execute(e.pool())
        .await
        .unwrap();
    let winner = run_kind(
        &e.indexer,
        &e.cx,
        provider.as_ref(),
        "widget",
        BackfillMode::Full,
        b,
        &token(),
    )
    .await
    .unwrap();
    assert_eq!(
        winner,
        KindOutcome::Completed {
            indexed: 250,
            removed: 0,
            skipped: 0
        }
    );
    let done = backfill_row(e.pool(), "widget").await;
    assert_eq!(done, (None, None, true, false));

    gate.release.notify_one();
    assert_eq!(loser.await.unwrap().unwrap(), KindOutcome::LeaseLost);
    assert_eq!(
        backfill_row(e.pool(), "widget").await,
        done,
        "the fenced update changed nothing"
    );
    assert_eq!(e.doc_count().await, 450);
    e.test.close().await.unwrap();
}

#[tokio::test]
async fn an_entity_reindexed_while_the_cleanup_runs_keeps_its_documents() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    seed(&provider, 1, 2);
    let (kept, orphan) = (id(1), id(2));
    for entity in [kept, orphan] {
        e.indexer
            .index_entity(&e.cx, provider.as_ref(), entity)
            .await
            .unwrap();
        provider.hide_from_list(entity);
    }
    // The run claims the kind and is held in its first (empty) listing.
    let gate = provider.gate_list_call(1);
    let run = {
        let (indexer, cx, provider) = (e.indexer.clone(), e.cx.clone(), provider.clone());
        tokio::spawn(async move {
            run_kind(
                &indexer,
                &cx,
                provider.as_ref(),
                "widget",
                BackfillMode::Full,
                Uuid::now_v7(),
                &token(),
            )
            .await
        })
    };
    gate.reached.notified().await;

    // An indexer takes the entity's row lock after the run started, and holds it.
    let (locked, proceed) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let held = e.indexer.clone().with_hooks(wrapt_search::IndexHooks {
        after_begin: None,
        after_lock: Some(hook(locked.clone(), proceed.clone())),
        after_documents: None,
    });
    let reindex = {
        let (cx, provider) = (e.cx.clone(), provider.clone());
        tokio::spawn(async move { held.index_entity(&cx, provider.as_ref(), kept).await })
    };
    locked.notified().await;

    // The listing ends; the cleanup deletes the orphan and then waits for the held row.
    gate.release.notify_one();
    wait_for_lock_waiter(e.pool()).await;
    proceed.notify_one();
    assert_eq!(
        reindex.await.unwrap().unwrap(),
        wrapt_search::IndexOutcome::Unchanged
    );
    assert_eq!(
        run.await.unwrap().unwrap(),
        KindOutcome::Completed {
            indexed: 0,
            removed: 1,
            skipped: 0
        }
    );
    assert_eq!(
        e.docs_of(kept).await.len(),
        1,
        "re-indexed during the cleanup: kept"
    );
    assert!(e.state_of(kept).await.is_some());
    assert!(
        e.docs_of(orphan).await.is_empty(),
        "the control entity was cleaned up"
    );
    assert!(e.state_of(orphan).await.is_none());
    e.test.close().await.unwrap();
}

#[tokio::test]
async fn an_index_transaction_begun_before_the_run_cannot_push_checked_at_below_it() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    seed(&provider, 1, 1);
    let entity = id(1);
    // An index transaction begins now, but is held before it takes the row lock.
    let (begun, go) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let early = e.indexer.clone().with_hooks(wrapt_search::IndexHooks {
        after_begin: Some(hook(begun.clone(), go.clone())),
        after_lock: None,
        after_documents: None,
    });
    let early_task = {
        let (cx, provider) = (e.cx.clone(), provider.clone());
        tokio::spawn(async move { early.index_entity(&cx, provider.as_ref(), entity).await })
    };
    begun.notified().await;

    // The run starts after that, indexes the entity and is held before its cleanup.
    let gate = provider.gate_list_call(2);
    let run = {
        let (indexer, cx, provider) = (e.indexer.clone(), e.cx.clone(), provider.clone());
        tokio::spawn(async move {
            run_kind(
                &indexer,
                &cx,
                provider.as_ref(),
                "widget",
                BackfillMode::Full,
                Uuid::now_v7(),
                &token(),
            )
            .await
        })
    };
    gate.reached.notified().await;
    let checked = |pool: PgPool| async move {
        query_scalar::<_, wrapt_core::Timestamp>(
            "SELECT checked_at FROM search.entity_state WHERE entity_id = $1",
        )
        .bind(entity)
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    let by_run = checked(e.pool().clone()).await;

    // The early transaction now takes the lock, after the run indexed the entity.
    go.notify_one();
    early_task.await.unwrap().unwrap();
    assert!(
        checked(e.pool().clone()).await >= by_run,
        "checked_at never goes back"
    );

    gate.release.notify_one();
    assert_eq!(
        run.await.unwrap().unwrap(),
        KindOutcome::Completed {
            indexed: 1,
            removed: 0,
            skipped: 0
        }
    );
    assert_eq!(e.docs_of(entity).await.len(), 1);
    e.test.close().await.unwrap();
}

#[tokio::test]
async fn a_cancelled_run_stops_before_indexing() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    seed(&provider, 1, 5);
    let cancel = CancellationToken::new();
    cancel.cancel();
    let outcome = run_kind(
        &e.indexer,
        &e.cx,
        provider.as_ref(),
        "widget",
        BackfillMode::Full,
        Uuid::now_v7(),
        &cancel,
    )
    .await
    .unwrap();
    assert_eq!(outcome, KindOutcome::Cancelled);
    assert_eq!(e.doc_count().await, 0);
    e.test.close().await.unwrap();
}

#[tokio::test]
async fn an_entity_the_provider_fails_on_permanently_is_skipped_and_nothing_is_cleaned_up() {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    seed(&provider, 1, 3);
    // An old, unlisted entity whose documents a cleanup would delete.
    let orphan = id(99);
    provider.put(orphan, Fixture::widget(99, "Orphan"));
    e.indexer
        .index_entity(&e.cx, provider.as_ref(), orphan)
        .await
        .unwrap();
    provider.hide_from_list(orphan);

    provider.fail_next_documents(ProviderError::Permanent("broken entity".into()));
    let outcome = run_kind(
        &e.indexer,
        &e.cx,
        provider.as_ref(),
        "widget",
        BackfillMode::Full,
        Uuid::now_v7(),
        &token(),
    )
    .await
    .unwrap();
    assert_eq!(
        outcome,
        KindOutcome::Completed {
            indexed: 2,
            removed: 0,
            skipped: 1
        }
    );
    assert_eq!(
        e.docs_of(orphan).await.len(),
        1,
        "no cleanup after a skipped entity"
    );
    assert_eq!(e.doc_count().await, 3, "two listed entities and the orphan");
    e.test.close().await.unwrap();
}

/// Page 1 holds an existing entity the provider fails on permanently; page 2 fails transiently
/// after page 1's checkpoint. Whoever finishes the run (the same job, or a run that took the
/// lease over) must not clean up: the permanent failure is part of the checkpoint.
async fn a_permanent_failure_before_a_transient_one_blocks_the_cleanup(takeover: bool) {
    let e = env().await;
    let provider = FixtureProvider::widgets();
    seed(&provider, 1, 250);
    let broken = id(1);
    e.indexer
        .index_entity(&e.cx, provider.as_ref(), broken)
        .await
        .unwrap();
    assert_eq!(e.docs_of(broken).await.len(), 1);

    let run = Uuid::now_v7();
    provider.fail_next_documents(ProviderError::Permanent("broken entity".into()));
    provider.fail_list_at_call(2);
    let err = run_kind(
        &e.indexer,
        &e.cx,
        provider.as_ref(),
        "widget",
        BackfillMode::Full,
        run,
        &token(),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, wrapt_search::IndexError::Retryable(_)),
        "{err:?}"
    );

    let second = if takeover {
        query("UPDATE search.backfill SET lease_until = now() - interval '1 minute'")
            .execute(e.pool())
            .await
            .unwrap();
        Uuid::now_v7()
    } else {
        run
    };
    let outcome = run_kind(
        &e.indexer,
        &e.cx,
        provider.as_ref(),
        "widget",
        BackfillMode::Full,
        second,
        &token(),
    )
    .await
    .unwrap();
    assert!(
        matches!(outcome, KindOutcome::Completed { removed: 0, .. }),
        "{outcome:?}"
    );
    assert_eq!(
        e.docs_of(broken).await.len(),
        1,
        "the failing entity keeps its documents"
    );
    let state: i64 = query_scalar("SELECT count(*) FROM search.entity_state WHERE entity_id = $1")
        .bind(broken)
        .fetch_one(e.pool())
        .await
        .unwrap();
    assert_eq!(state, 1);
    e.test.close().await.unwrap();
}

#[tokio::test]
async fn a_resumed_run_remembers_a_permanent_failure_of_an_earlier_page() {
    a_permanent_failure_before_a_transient_one_blocks_the_cleanup(false).await;
}

#[tokio::test]
async fn a_run_that_took_the_lease_over_remembers_a_permanent_failure_of_an_earlier_page() {
    a_permanent_failure_before_a_transient_one_blocks_the_cleanup(true).await;
}

#[tokio::test]
async fn the_job_arguments_select_kinds_and_are_validated() {
    let widgets = FixtureProvider::widgets();
    seed(&widgets, 1, 3);
    let gadgets = FixtureProvider::new("gadgets", &["gadget"], &["GD"], &[]);
    let mut f = Fixture::widget(1, "Gadget");
    f.reference = "GD-1".parse().unwrap();
    f.kind = "gadget".to_owned();
    gadgets.put(id(500), f);
    let j = jobs_env(Providers::new(vec![widgets.clone(), gadgets.clone()]).unwrap()).await;

    let report = j
        .run(json!({"mode": "full", "kinds": ["gadget", "nope"]}))
        .await;
    assert_eq!(report.completed, 1);
    assert_eq!(j.env.doc_count().await, 1, "only the gadget kind ran");
    assert_eq!(widgets.list_calls.load(Ordering::SeqCst), 0);

    let report = j.run(json!({"mode": "sideways"})).await;
    assert_eq!(
        report.discarded, 1,
        "undecodable arguments are a permanent failure"
    );
    let report = j.run(json!({"mode": "full", "extra": 1})).await;
    assert_eq!(report.discarded, 1);
    j.env.test.close().await.unwrap();
}

#[tokio::test]
async fn two_plugins_may_use_the_same_word_for_their_records() {
    let widgets = FixtureProvider::widgets();
    seed(&widgets, 1, 2);
    let others = FixtureProvider::new("others", &["widget"], &["OW"], &[]);
    let mut theirs = Fixture::widget(1, "Theirs");
    theirs.reference = "OW-1".parse().unwrap();
    others.put(id(500), theirs);
    let providers = Providers::empty();
    let both: Vec<Arc<dyn wrapt_search_api::SearchProvider>> = vec![widgets.clone(), others];
    providers.attach_installed(move || both.clone());
    assert_eq!(providers.kinds(), ["others.widget", "widgets.widget"]);
    assert!(providers.by_kind("widget").is_none());

    let j = jobs_env(providers).await;
    assert_eq!(j.run(json!({"mode": "missing"})).await.completed, 1);
    assert_eq!(j.env.doc_count().await, 3);
    for kind in ["others.widget", "widgets.widget"] {
        assert!(backfill_row(j.env.pool(), kind).await.2, "{kind}");
    }

    // The cleanup of the one leaves the records of the other.
    widgets.remove(id(2));
    let one = json!({"mode": "full", "kinds": ["widgets.widget"]});
    assert_eq!(j.run(one).await.completed, 1);
    assert_eq!(j.env.docs_of(id(2)).await.len(), 0);
    assert_eq!(j.env.docs_of(id(500)).await.len(), 1);
    j.env.test.close().await.unwrap();
}
