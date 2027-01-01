//! The queue of records that wait for the index: a record that fails or whose plugin is away waits
//! without holding back the others.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::support;

use sqlx::PgPool;
use support::widgets::{WidgetsEnv, fixture, widgets_env};
use support::{FixtureProvider, system_cx};
use uuid::Uuid;
use wrapt_core::time::SystemClock;
use wrapt_graph::Acl;
use wrapt_jobs::{JobWakes, SingletonConfig, Singletons};
use wrapt_search::{JOB_KIND, Providers, QUEUE_WAKE, QueueRunner};
use wrapt_search_api::{ProviderError, SearchProvider};
use wrapt_testkit::events::drain;

/// Seconds until it is tried next, attempts, last error; oldest record first.
async fn waiting(pool: &PgPool) -> Vec<(Uuid, i64, i64, Option<String>)> {
    sqlx::query_as(
        "SELECT entity_id, round(extract(epoch FROM due_at - clock_timestamp()))::bigint, attempts, \
         last_error FROM search.queue ORDER BY queued_at",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn make_due(pool: &PgPool) {
    sqlx::query("UPDATE search.queue SET due_at = clock_timestamp()")
        .execute(pool)
        .await
        .unwrap();
}

async fn put(pool: &PgPool, module: &str, ids: &[Uuid]) {
    sqlx::query("SELECT wrapt_api_v1.search_queue($1, $2)")
        .bind(module)
        .bind(ids)
        .execute(pool)
        .await
        .unwrap();
}

fn runner(w: &WidgetsEnv, providers: Vec<Arc<FixtureProvider>>, wakes: &JobWakes) -> QueueRunner {
    let providers = providers.into_iter().map(|p| p as _).collect();
    QueueRunner::new(
        Providers::new(providers).unwrap(),
        w.db().clone(),
        system_cx(),
        wakes.clone(),
    )
}

async fn until_indexed(w: &WidgetsEnv, id: Uuid) {
    let started = std::time::Instant::now();
    while w.env.docs_of(id).await.is_empty() {
        assert!(started.elapsed() < Duration::from_secs(8), "not indexed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_record_that_fails_waits_and_the_others_go_on() {
    let w = widgets_env().await;
    let pool = w.env.pool();
    let (bad, _) = w.create("Broken", Acl::org()).await;
    let (good, _) = w.create("Fine", Acl::org()).await;
    // The first event fails twice: together with what else is due, and alone.
    w.provider
        .fail_documents_at_call(1, ProviderError::Retryable("timeout".into()));
    w.provider
        .fail_next_documents(ProviderError::Retryable("timeout".into()));
    let report = drain(&w.events, w.db()).await.unwrap();
    assert_eq!(
        (
            report.handled["search.indexer"],
            report.parked["search.indexer"]
        ),
        (2, 0)
    );
    assert_eq!(w.env.docs_of(good).await.len(), 1);
    assert_eq!(w.env.docs_of(bad).await.len(), 0);
    let line = waiting(pool).await;
    assert_eq!((line.len(), line[0].0, line[0].2), (1, bad, 1));
    assert!((8..=10).contains(&line[0].1), "{line:?}");
    assert_eq!(line[0].3.as_deref(), Some("retryable: provider: timeout"));

    let runner = runner(&w, vec![w.provider.clone()], &JobWakes::new());
    runner.run_once().await.unwrap();
    assert_eq!(w.env.docs_of(bad).await.len(), 0, "not yet due");
    // Later and later, and a day when trying again cannot help.
    for (error, seconds) in [
        (ProviderError::Retryable("timeout".into()), 20),
        (ProviderError::Permanent("too long".into()), 86_400),
    ] {
        make_due(pool).await;
        let calls = w.provider.calls();
        w.provider.fail_documents_at_call(calls + 1, error.clone());
        w.provider.fail_next_documents(error);
        // `fail_next_documents` answers the second call.
        runner.run_once().await.unwrap();
        let line = waiting(pool).await;
        assert!((seconds - 2..=seconds).contains(&line[0].1), "{line:?}");
    }
    make_due(pool).await;
    runner.run_once().await.unwrap();
    assert_eq!(w.env.docs_of(bad).await.len(), 1);
    assert_eq!(waiting(pool).await, []);
    w.env.test.close().await.unwrap();
}

#[tokio::test]
async fn the_records_of_a_plugin_that_is_away_wait_for_it() {
    let w = widgets_env().await;
    let pool = w.env.pool();
    w.provider.elsewhere(true);
    let (id, reference) = w.create("Plan", Acl::org()).await;
    // An event of the server touches a record of the plugin: the server does not ask the plugin.
    let report = drain(&w.events, w.db()).await.unwrap();
    assert_eq!(report.handled["search.indexer"], 1);
    assert_eq!(w.provider.calls(), 0);

    let other = FixtureProvider::new("others", &["other"], &["OT"], &["others.other.created"]);
    let there = Uuid::now_v7();
    other.put(
        there,
        support::Fixture {
            kind: "other".to_owned(),
            reference: "OT-1".parse().unwrap(),
            ..fixture(&reference, 1, "There", &Acl::org())
        },
    );
    put(pool, "others", &[there]).await;
    let runner = runner(&w, vec![w.provider.clone(), other], &JobWakes::new());
    for _ in 0..3 {
        runner.run_once().await.unwrap();
    }
    assert_eq!(w.env.docs_of(there).await.len(), 1);
    let line = waiting(pool).await;
    assert_eq!((line.len(), line[0].0, line[0].2), (1, id, 0));
    assert!(line[0].1 <= 0, "still due: {line:?}");

    w.provider.elsewhere(false);
    runner.run_once().await.unwrap();
    assert_eq!(w.env.docs_of(id).await.len(), 1);
    assert_eq!(waiting(pool).await, []);
    w.env.test.close().await.unwrap();
}

#[tokio::test]
async fn a_backfill_leaves_a_plugin_that_is_away_out_without_failing() {
    let w = widgets_env().await;
    w.provider.elsewhere(true);
    w.create("Plan", Acl::org()).await;
    let outcome = wrapt_search::run_kind(
        &w.env.indexer,
        &system_cx(),
        w.provider.as_ref(),
        "widget",
        wrapt_search::BackfillMode::Missing,
        Uuid::now_v7(),
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;
    assert!(
        matches!(outcome, Err(wrapt_search::IndexError::Away(_))),
        "{JOB_KIND}: {outcome:?}"
    );
    w.env.test.close().await.unwrap();
}

#[tokio::test]
async fn a_record_queued_again_while_it_is_indexed_is_indexed_again() {
    let w = widgets_env().await;
    let pool = w.env.pool();
    let (id, reference) = w.create("Before", Acl::org()).await;
    put(pool, "widgets", &[id]).await;
    let gate = w.provider.gate_next_documents();
    let runner = runner(&w, vec![w.provider.clone()], &JobWakes::new());
    let work = tokio::spawn(async move { runner.run_once().await });
    gate.reached.notified().await;
    // The provider has read the old title.
    w.provider
        .put(id, fixture(&reference, 2, "After", &Acl::org()));
    put(pool, "widgets", &[id]).await;
    gate.release.notify_one();
    work.await.unwrap().unwrap();
    assert_eq!(w.env.docs_of(id).await[0].2, "After");
    assert_eq!(w.provider.calls(), 2);
    assert_eq!(waiting(pool).await, []);
    w.env.test.close().await.unwrap();
}

#[tokio::test]
async fn a_slow_plugin_delays_nobody_and_a_wake_starts_the_work() {
    let w = widgets_env().await;
    let pool = w.env.pool().clone();
    let (slow, _) = w.create("Slow", Acl::org()).await;
    let quick = FixtureProvider::new("others", &["other"], &["OT"], &["others.other.created"]);
    let there = Uuid::now_v7();
    quick.put(
        there,
        support::Fixture {
            kind: "other".to_owned(),
            reference: "OT-1".parse().unwrap(),
            ..fixture(&"OT-1".parse().unwrap(), 1, "Quick", &Acl::org())
        },
    );
    let gate = w.provider.gate_next_documents();
    let wakes = JobWakes::new();
    let singletons = Singletons::new(
        w.db().clone(),
        system_cx(),
        Arc::new(SystemClock),
        SingletonConfig::default(),
    );
    let stop = tokio_util::sync::CancellationToken::new();
    put(&pool, "widgets", &[slow]).await;
    let runner = runner(&w, vec![w.provider.clone(), quick], &wakes);
    let until = stop.clone().cancelled_owned();
    let work = tokio::spawn(async move { runner.run_as_singleton(&singletons, until).await });
    gate.reached.notified().await;
    put(&pool, "others", &[there]).await;
    // What the listener does with a notification of `jobs_wake`.
    wakes.handle_notification(QUEUE_WAKE);
    until_indexed(&w, there).await;
    assert_eq!(w.env.docs_of(slow).await.len(), 0);
    gate.release.notify_one();
    until_indexed(&w, slow).await;
    stop.cancel();
    work.await.unwrap().unwrap();
    w.env.test.close().await.unwrap();
}

#[tokio::test]
async fn a_plugin_gets_its_turn_as_soon_as_it_is_installed() {
    let w = widgets_env().await;
    let pool = w.env.pool().clone();
    w.provider.elsewhere(true);
    let there: Arc<Mutex<Vec<Arc<dyn SearchProvider>>>> = Arc::default();
    let providers = Providers::empty();
    let list = there.clone();
    providers.attach_installed(move || list.lock().unwrap().clone());
    assert!(providers.is_empty());
    let singletons = Singletons::new(
        w.db().clone(),
        system_cx(),
        Arc::new(SystemClock),
        SingletonConfig::default(),
    );
    let (wakes, stop) = (JobWakes::new(), tokio_util::sync::CancellationToken::new());
    let runner = QueueRunner::new(
        providers.clone(),
        w.db().clone(),
        system_cx(),
        wakes.clone(),
    );
    let until = stop.clone().cancelled_owned();
    let work = tokio::spawn(async move { runner.run_as_singleton(&singletons, until).await });

    let (first, _) = w.create("First", Acl::org()).await;
    put(&pool, "widgets", &[first]).await;
    w.provider.elsewhere(false);
    there.lock().unwrap().push(w.provider.clone());
    assert_eq!(providers.by_prefix("WG").unwrap().module(), "widgets");
    assert_eq!(
        providers.by_kind("widgets.widget").unwrap().module(),
        "widgets"
    );
    assert_eq!(providers.kinds(), ["widgets.widget"]);
    wakes.handle_notification(QUEUE_WAKE);
    until_indexed(&w, first).await;

    // Removed: what comes meanwhile waits until it is there again.
    there.lock().unwrap().clear();
    let (second, _) = w.create("Second", Acl::org()).await;
    put(&pool, "widgets", &[second]).await;
    for _ in 0..3 {
        wakes.handle_notification(QUEUE_WAKE);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(w.env.docs_of(second).await.len(), 0);
    there.lock().unwrap().push(w.provider.clone());
    wakes.handle_notification(QUEUE_WAKE);
    until_indexed(&w, second).await;
    stop.cancel();
    work.await.unwrap().unwrap();
    w.env.test.close().await.unwrap();
}
