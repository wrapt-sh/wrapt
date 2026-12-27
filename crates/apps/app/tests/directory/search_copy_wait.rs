//! The Directory's search provider waits for the CRM's copy into the Directory before it lists
//! people and organizations (a listing over an incomplete copy would make the backfill's cleanup
//! delete the documents of the records the copy has not brought yet), but only while that copy
//! can run. The copy, `crm.directory_backfill`, is held while the CRM or the Directory is not
//! enabled, so on an installation that leaves the CRM off from its setup it never completes; the
//! five-minute `search.backfill` run must still complete instead of failing on every attempt.
//! Needs `WRAPT_TEST_DATABASE_URL`.

use serde_json::Value;
use wrapt_core::Ctx;
use wrapt_plugins_api::PluginState;
use wrapt_search::BackfillMode;
use wrapt_search_api::ProviderError;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

use crate::support::{self, TestApp};

async fn set_state(t: &TestApp, plugin: &str, state: PluginState) {
    sqlx::query("UPDATE plugins.plugin SET state = $2 WHERE id = $1")
        .bind(plugin)
        .bind(state.as_str())
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app
        .platform
        .plugin_gate
        .refresh(&t.app.platform.plugins)
        .await
        .unwrap();
}

async fn copy_completed(t: &TestApp) -> bool {
    sqlx::query_scalar("SELECT backfill_completed_at IS NOT NULL FROM directory.sync_state")
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

/// Enqueues the job the `search.backfill.missing` schedule enqueues and drains the queue; with
/// `clock` the drain advances the clock past each retry's delay, so a job that keeps failing
/// spends its attempts and is discarded. Returns the job's state and errors.
async fn run_missing_backfill(t: &TestApp, clock: bool) -> (String, Value) {
    support::sync_jobs(t).await;
    let cx = Ctx::system("test", t.clock.clone());
    let jobs = t.app.platform.late_jobs.get().unwrap();
    let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_jobs::SCHEMA, &cx)
        .await
        .unwrap();
    let job = jobs
        .enqueue(&mut tx, BackfillMode::Missing.reindex_draft(None))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let opts = if clock {
        DrainOptions::new().with_clock(t.clock.clone())
    } else {
        DrainOptions::new()
    };
    drain_until_idle(&t.app.jobs, t.test.db(), opts)
        .await
        .unwrap();
    sqlx::query_as("SELECT state, errors FROM jobs.job WHERE id = $1")
        .bind(job.id().as_uuid())
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

/// Whether a backfill run completed `kind`.
async fn kind_completed(t: &TestApp, kind: &str) -> bool {
    sqlx::query_scalar::<_, bool>(
        "SELECT completed_at IS NOT NULL FROM search.backfill WHERE kind = $1",
    )
    .bind(kind)
    .fetch_optional(t.test.admin())
    .await
    .unwrap()
    .unwrap_or(false)
}

/// Switches `off` to disabled on a new app, whose copy never ran, and runs the missing-kinds
/// backfill to its end: it completes every kind, people and organizations included.
async fn completes_with(off: &[&str]) {
    let t = support::app_with(Vec::new()).await;
    for plugin in off {
        set_state(&t, plugin, PluginState::Disabled).await;
    }
    assert!(!copy_completed(&t).await, "the copy never ran");

    let (state, errors) = run_missing_backfill(&t, true).await;

    assert_eq!(state, "completed", "{errors}");
    for kind in ["person", "company", "task"] {
        assert!(kind_completed(&t, kind).await, "{kind} is indexed");
    }
    // Nothing waits for the copy, and nothing was copied.
    assert!(!copy_completed(&t).await);
}

/// The owner's desktop installation (2026-12-09): the CRM and the Directory switched off in
/// setup, so the copy never ran. Every attempt failed with "the directory copy of the CRM is not
/// complete yet" after the other kinds had completed, and the job was discarded after its fifth
/// attempt, every five minutes.
#[tokio::test]
async fn the_missing_backfill_completes_with_the_crm_and_the_directory_off() {
    completes_with(&["crm", "directory"]).await;
}

/// The CRM alone off holds the copy too.
#[tokio::test]
async fn the_missing_backfill_completes_with_the_crm_off() {
    completes_with(&["crm"]).await;
}

/// While the copy can run (the CRM and the Directory are enabled) the provider still waits for
/// it, so the cleanup never deletes the documents of records the copy has not brought yet; the
/// other kinds complete in the same attempt. Once the copy is complete the provider lists.
#[tokio::test]
async fn while_the_copy_can_run_the_provider_waits_for_it() {
    let t = support::app_with(Vec::new()).await;
    let p = &t.app.platform;
    let cx = Ctx::system("test", t.clock.clone());
    assert!(!copy_completed(&t).await);
    let provider = p.search_providers.by_kind("person").unwrap();
    assert!(matches!(
        provider.list_ids(&cx, "person", None, 10).await,
        Err(ProviderError::Retryable(_))
    ));

    // One attempt, without moving the clock past the retry delay.
    let (state, errors) = run_missing_backfill(&t, false).await;
    assert_eq!(state, "retryable", "{errors}");
    assert!(errors.to_string().contains("not complete yet"), "{errors}");
    for kind in ["person", "company"] {
        assert!(!kind_completed(&t, kind).await, "{kind} waits for the copy");
    }
    assert!(kind_completed(&t, "task").await, "the other kinds complete");

    // The copy runs and completes; the provider lists again.
    assert!(
        wrapt_app::modules::crm::directory_backfill(p)
            .run(&cx, 7, || false)
            .await
            .unwrap()
            .done
    );
    assert!(copy_completed(&t).await);
    assert!(provider.list_ids(&cx, "person", None, 10).await.is_ok());
}
