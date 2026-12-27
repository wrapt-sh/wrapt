//! `sync` and `check` against a real database (plan T3).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use jiff::SignedDuration;
use sqlx::{PgPool, query, query_scalar};
use support::{Env, builder, env, schedule, snapshot, system_cx};
use wrapt_core::time::Clock;
use wrapt_jobs::{Generation, Jobs, JobsError, QueueSpec, StaticSchedule, SyncReport};
use wrapt_testkit::{TestDb, manual_clock};

#[test]
fn weak_jobs_tracks_the_last_strong_handle() {
    let jobs = builder(manual_clock()).build().unwrap();
    let clone = jobs.clone();
    let weak: wrapt_jobs::WeakJobs = jobs.downgrade();
    let weak_clone = weak.clone();
    assert!(format!("{weak:?}").starts_with("WeakJobs"));
    drop(jobs);
    let upgraded = weak.upgrade().unwrap();
    assert!(std::ptr::eq(clone.metrics(), upgraded.metrics()));
    assert!(Arc::ptr_eq(clone.clock(), upgraded.clock()));
    drop(clone);
    assert!(weak_clone.upgrade().is_some());
    drop(upgraded);
    assert!(weak.upgrade().is_none());
    assert!(weak_clone.upgrade().is_none());
}

#[test]
fn handler_with_weak_jobs_does_not_keep_its_registry_alive() {
    let binding = Arc::new(std::sync::OnceLock::new());
    let handler_binding = Arc::clone(&binding);
    let resource = Arc::new(());
    let handler_resource = Arc::clone(&resource);
    let handler = support::fixtures::handler(move |_cx| {
        let _resource = &handler_resource;
        let _jobs = handler_binding
            .get()
            .and_then(wrapt_jobs::WeakJobs::upgrade);
        Box::pin(std::future::ready(Ok(())))
    });
    let jobs = Jobs::builder(manual_clock())
        .job_kind(support::spec("fx.weak", "default"), handler)
        .build()
        .unwrap();
    binding.set(jobs.downgrade()).unwrap();
    assert_eq!(Arc::strong_count(&resource), 2);
    drop(jobs);
    assert_eq!(Arc::strong_count(&resource), 1);
    assert!(binding.get().unwrap().upgrade().is_none());
}

#[tokio::test]
async fn upgraded_jobs_enqueues_in_the_callers_transaction() {
    use serde_json::json;
    use wrapt_db::Tx;
    use wrapt_fixture_widgets::SCHEMA as WIDGETS;
    use wrapt_jobs::{Enqueued, JobDraft};

    let env = env().await;
    let weak = env.jobs.downgrade();
    let jobs = weak.upgrade().unwrap();
    drop(env.jobs);
    let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    jobs.enqueue(&mut tx, JobDraft::new("fx.ok", &json!({})))
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    let count: i64 = query_scalar("SELECT count(*) FROM jobs.job")
        .fetch_one(env.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 0);

    let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    let enqueued = jobs
        .enqueue(&mut tx, JobDraft::new("fx.ok", &json!({"widget": 7})))
        .await
        .unwrap();
    assert!(matches!(enqueued, Enqueued::New(_)));
    tx.commit().await.unwrap();
    let stored: serde_json::Value = query_scalar("SELECT args FROM jobs.job WHERE id = $1")
        .bind(enqueued.id().as_uuid())
        .fetch_one(env.test.admin())
        .await
        .unwrap();
    assert_eq!(stored, json!({"widget": 7}));
    drop(jobs);
    assert!(weak.upgrade().is_none());
}

/// A registry with the fixture kinds, the given schedules and the given `default` limit.
fn registry(env: &Env, schedules: Vec<StaticSchedule>, default_limit: u32) -> Jobs {
    let mut b = builder(env.clock.clone() as Arc<dyn Clock>)
        .queue(QueueSpec::new("default", default_limit));
    for s in schedules {
        b = b.schedule(s);
    }
    b.build().unwrap()
}

async fn sync(env: &Env, jobs: &Jobs, generation: u64) -> Result<SyncReport, JobsError> {
    jobs.sync(
        &env.db,
        &system_cx(env.clock.clone()),
        Generation(generation),
    )
    .await
}

async fn schedule_row(
    pool: &PgPool,
    name: &str,
) -> (String, String, bool, String, Option<String>, String) {
    sqlx::query_as(
        "SELECT cron, next_run_at::text, enabled, next_fire_local, last_fire_local, source \
         FROM jobs.schedule WHERE name = $1",
    )
    .bind(name)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn fresh() -> Env {
    // `env()` reconciles the plain fixture registry at generation 1; these tests start from it.
    env().await
}

#[tokio::test]
async fn sync_inserts_queue_rows_and_schedules_from_the_manual_clock() {
    let env = fresh().await;
    let jobs = registry(
        &env,
        vec![schedule("fx.quarter", "fx.ok", "*/15 * * * *")],
        16,
    );
    let report = sync(&env, &jobs, 2).await.unwrap();
    assert_eq!(report.schedules_created, ["fx.quarter"]);
    let pool = env.test.admin();
    let queues: Vec<(String, i64, bool)> =
        sqlx::query_as("SELECT name, max_concurrency, paused FROM jobs.queue ORDER BY name")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(queues.len(), 8);
    assert!(queues.contains(&("default".to_owned(), 16, false)));
    assert!(queues.contains(&("llm".to_owned(), 8, false)));
    // 2026-10-20T13:06:11Z is 15:06:11 CEST; the next quarter hour is 15:15 CEST = 13:15Z.
    let (cron, next_run_at, enabled, next_local, last_local, source) =
        schedule_row(pool, "fx.quarter").await;
    assert_eq!(cron, "*/15 * * * *");
    assert_eq!(next_run_at, "2026-10-20 13:15:00+00");
    assert!(enabled);
    assert_eq!(next_local, "2026-10-20T15:15:00");
    assert_eq!(last_local, None);
    assert_eq!(source, "static");
    let (args, queue, kind, actor): (serde_json::Value, Option<String>, String, serde_json::Value) =
        sqlx::query_as(
            "SELECT args, queue, kind, actor FROM jobs.schedule WHERE name = 'fx.quarter'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(args, serde_json::json!({"scope": "all"}));
    assert_eq!(queue, None);
    assert_eq!(kind, "fx.ok");
    assert_eq!(actor["type"], "system");
    let (generation, by): (i64, String) =
        sqlx::query_as("SELECT generation, reconciled_by FROM jobs.reconcile WHERE id = 1")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(generation, 2);
    assert!(by.contains("deploy"));
}

#[tokio::test]
async fn a_second_sync_changes_nothing() {
    let env = fresh().await;
    let jobs = registry(
        &env,
        vec![schedule("fx.quarter", "fx.ok", "*/15 * * * *")],
        16,
    );
    sync(&env, &jobs, 2).await.unwrap();
    let pool = env.test.admin();
    let before = (
        snapshot(pool, "jobs.queue").await,
        snapshot(pool, "jobs.schedule").await,
    );
    env.clock.advance(SignedDuration::from_mins(7));
    // The same generation and a higher one with the same definitions are both no-ops.
    let report = sync(&env, &jobs, 2).await.unwrap();
    assert_eq!(report, SyncReport::default());
    let report = sync(&env, &jobs, 3).await.unwrap();
    assert_eq!(report, SyncReport::default());
    let after = (
        snapshot(pool, "jobs.queue").await,
        snapshot(pool, "jobs.schedule").await,
    );
    assert_eq!(before, after);
}

#[tokio::test]
async fn changing_the_cron_recomputes_the_next_run_and_keeps_the_last_fire() {
    let env = fresh().await;
    let jobs = registry(
        &env,
        vec![schedule("fx.quarter", "fx.ok", "*/15 * * * *")],
        16,
    );
    sync(&env, &jobs, 2).await.unwrap();
    let pool = env.test.admin();
    query("UPDATE jobs.schedule SET last_fire_local = '2026-10-20T15:00:00' WHERE name = 'fx.quarter'")
        .execute(pool)
        .await
        .unwrap();
    let changed = registry(
        &env,
        vec![schedule("fx.quarter", "fx.ok", "0 18 * * *")],
        16,
    );
    let report = sync(&env, &changed, 3).await.unwrap();
    assert_eq!(report.schedules_updated, ["fx.quarter"]);
    let (cron, next_run_at, enabled, next_local, last_local, _) =
        schedule_row(pool, "fx.quarter").await;
    assert_eq!(cron, "0 18 * * *");
    assert_eq!(next_local, "2026-10-20T18:00:00");
    assert_eq!(next_run_at, "2026-10-20 16:00:00+00");
    assert!(enabled);
    assert_eq!(last_local.as_deref(), Some("2026-10-20T15:00:00"));
}

#[tokio::test]
async fn a_missing_static_schedule_is_disabled_and_a_dynamic_one_is_untouched() {
    let env = fresh().await;
    let jobs = registry(
        &env,
        vec![schedule("fx.quarter", "fx.ok", "*/15 * * * *")],
        16,
    );
    sync(&env, &jobs, 2).await.unwrap();
    let pool = env.test.admin();
    query(
        "INSERT INTO jobs.schedule (id, name, source, cron, timezone, kind, args, next_run_at, \
           next_fire_local, actor, created_at, updated_at) \
         VALUES (gen_random_uuid(), 'loops.l1', 'dynamic', '* * * * *', 'UTC', 'fx.ok', '{}', now(), \
           '2026-01-01T00:00:00', '{}', now(), now())",
    )
    .execute(pool)
    .await
    .unwrap();
    let dynamic_before = snapshot(pool, "jobs.schedule").await;
    let without = registry(&env, vec![], 16);
    let report = sync(&env, &without, 3).await.unwrap();
    assert_eq!(report.schedules_disabled, ["fx.quarter"]);
    assert!(!schedule_row(pool, "fx.quarter").await.2);
    let dynamic_after: Vec<String> = snapshot(pool, "jobs.schedule")
        .await
        .into_iter()
        .filter(|r| r.contains("loops.l1"))
        .collect();
    let dynamic_before: Vec<String> = dynamic_before
        .into_iter()
        .filter(|r| r.contains("loops.l1"))
        .collect();
    assert_eq!(dynamic_before, dynamic_after);
    // Registering it again enables it with a fresh next fire.
    env.clock.advance(SignedDuration::from_hours(1));
    let report = sync(&env, &jobs, 4).await.unwrap();
    assert_eq!(report.schedules_updated, ["fx.quarter"]);
    assert!(schedule_row(pool, "fx.quarter").await.2);
}

#[tokio::test]
async fn a_code_schedule_cannot_take_a_dynamic_schedules_name() {
    let env = fresh().await;
    query(
        "INSERT INTO jobs.schedule (id, name, source, cron, timezone, kind, args, next_run_at, \
           next_fire_local, actor, created_at, updated_at) \
         VALUES (gen_random_uuid(), 'fx.quarter', 'dynamic', '* * * * *', 'UTC', 'fx.ok', '{}', now(), \
           '2026-01-01T00:00:00', '{}', now(), now())",
    )
    .execute(env.test.admin())
    .await
    .unwrap();
    let jobs = registry(
        &env,
        vec![schedule("fx.quarter", "fx.ok", "*/15 * * * *")],
        16,
    );
    let e = sync(&env, &jobs, 2).await.unwrap_err();
    assert!(matches!(e, JobsError::Invalid(_)), "{e}");
}

#[tokio::test]
async fn paused_survives_a_sync_and_a_lowered_limit_is_applied() {
    let env = fresh().await;
    let pool = env.test.admin();
    query("UPDATE jobs.queue SET paused = true WHERE name = 'llm'")
        .execute(pool)
        .await
        .unwrap();
    let jobs = registry(&env, vec![], 5);
    let report = sync(&env, &jobs, 2).await.unwrap();
    assert_eq!(report.queues_changed, ["default"]);
    let paused: bool = query_scalar("SELECT paused FROM jobs.queue WHERE name = 'llm'")
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(paused);
    let limit: i64 = query_scalar("SELECT max_concurrency FROM jobs.queue WHERE name = 'default'")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(limit, 5);
}

#[tokio::test]
async fn concurrent_syncs_both_succeed() {
    let env = fresh().await;
    let jobs = registry(
        &env,
        vec![schedule("fx.quarter", "fx.ok", "*/15 * * * *")],
        16,
    );
    let (a, b) = tokio::join!(sync(&env, &jobs, 2), sync(&env, &jobs, 2));
    a.unwrap();
    b.unwrap();
    let n: i64 = query_scalar("SELECT count(*) FROM jobs.schedule WHERE name = 'fx.quarter'")
        .fetch_one(env.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 1);
}

/// The old binary's registry and the new one's: a changed cron, an added and a removed schedule
/// and a lowered queue limit.
fn old_and_new(env: &Env) -> (Jobs, Jobs) {
    let old = registry(
        env,
        vec![
            schedule("fx.changed", "fx.ok", "*/15 * * * *"),
            schedule("fx.removed", "fx.ok", "0 * * * *"),
        ],
        16,
    );
    let new = registry(
        env,
        vec![
            schedule("fx.changed", "fx.ok", "*/30 * * * *"),
            schedule("fx.added", "fx.ok", "5 4 * * *"),
        ],
        10,
    );
    (old, new)
}

#[tokio::test]
async fn an_old_binary_checks_without_writing_what_a_new_deploy_defined() {
    let env = fresh().await;
    let (old, new) = old_and_new(&env);
    sync(&env, &old, 1).await.unwrap();
    env.clock.advance(SignedDuration::from_mins(3));
    let report = sync(&env, &new, 2).await.unwrap();
    assert_eq!(report.schedules_created, ["fx.added"]);
    assert_eq!(report.schedules_updated, ["fx.changed"]);
    assert_eq!(report.schedules_disabled, ["fx.removed"]);
    assert_eq!(report.queues_changed, ["default"]);

    let pool = env.test.admin();
    let before = (
        snapshot(pool, "jobs.queue").await,
        snapshot(pool, "jobs.schedule").await,
        snapshot(pool, "jobs.reconcile").await,
    );
    env.clock.advance(SignedDuration::from_mins(3));
    let check = old.check(&env.db).await.unwrap();
    assert_eq!(check.queue_limits_differ, ["default"]);
    assert_eq!(check.schedules_differ, ["fx.changed"]);
    assert_eq!(check.schedules_disabled, ["fx.removed"]);
    assert!(check.schedules_missing.is_empty());
    let after = (
        snapshot(pool, "jobs.queue").await,
        snapshot(pool, "jobs.schedule").await,
        snapshot(pool, "jobs.reconcile").await,
    );
    assert_eq!(before, after, "check writes nothing");
    // The rows still hold the new definitions, column by column.
    let (cron, ..) = schedule_row(pool, "fx.changed").await;
    assert_eq!(cron, "*/30 * * * *");
    assert!(schedule_row(pool, "fx.added").await.2);
    assert!(!schedule_row(pool, "fx.removed").await.2);
    // The new binary agrees with the database.
    assert_eq!(
        new.check(&env.db).await.unwrap(),
        wrapt_jobs::CheckReport::default()
    );
}

#[tokio::test]
async fn a_stale_reconciler_finishing_after_the_newer_one_changes_nothing() {
    let env = fresh().await;
    let (old, new) = old_and_new(&env);
    sync(&env, &new, 2).await.unwrap();
    let pool = env.test.admin();
    let before = (
        snapshot(pool, "jobs.queue").await,
        snapshot(pool, "jobs.schedule").await,
    );
    env.clock.advance(SignedDuration::from_mins(3));
    let e = sync(&env, &old, 1).await.unwrap_err();
    assert!(
        matches!(
            e,
            JobsError::StaleGeneration {
                given: 1,
                stored: 2
            }
        ),
        "{e}"
    );
    let after = (
        snapshot(pool, "jobs.queue").await,
        snapshot(pool, "jobs.schedule").await,
    );
    assert_eq!(before, after);
}

#[tokio::test]
async fn generation_one_then_two_leaves_the_new_definitions() {
    let env = fresh().await;
    let (old, new) = old_and_new(&env);
    sync(&env, &old, 1).await.unwrap();
    sync(&env, &new, 2).await.unwrap();
    let (cron, ..) = schedule_row(env.test.admin(), "fx.changed").await;
    assert_eq!(cron, "*/30 * * * *");
}

#[tokio::test]
async fn overlapping_syncs_run_one_after_the_other_and_the_newest_generation_wins() {
    for newest_first in [false, true] {
        let env = fresh().await;
        let (old, new) = old_and_new(&env);
        // Generations 2 (the old registry) and 3 (the new one) start together.
        let (a, b) = if newest_first {
            let (b, a) = tokio::join!(sync(&env, &new, 3), sync(&env, &old, 2));
            (a, b)
        } else {
            tokio::join!(sync(&env, &old, 2), sync(&env, &new, 3))
        };
        b.unwrap();
        assert!(
            a.is_ok()
                || matches!(
                    a,
                    Err(JobsError::StaleGeneration {
                        given: 2,
                        stored: 3
                    })
                ),
            "{a:?}"
        );
        let pool = env.test.admin();
        let generation: i64 = query_scalar("SELECT generation FROM jobs.reconcile")
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(generation, 3);
        assert_eq!(schedule_row(pool, "fx.changed").await.0, "*/30 * * * *");
        // Whether the old registry's `fx.removed` was ever stored or not, it is not enabled.
        let enabled: i64 = query_scalar(
            "SELECT count(*) FROM jobs.schedule WHERE name = 'fx.removed' AND enabled",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(enabled, 0);
        let limit: i64 =
            query_scalar("SELECT max_concurrency FROM jobs.queue WHERE name = 'default'")
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(limit, 10);
    }
}

#[tokio::test]
async fn check_fails_when_a_served_queue_has_no_row() {
    let test = TestDb::new().await.unwrap();
    let clock = manual_clock();
    let jobs = builder(clock.clone() as Arc<dyn Clock>).build().unwrap();
    let e = jobs.check(&support::db(&test)).await.unwrap_err();
    let JobsError::NotReconciled { missing } = e else {
        panic!("{e}")
    };
    assert_eq!(missing.len(), 8);
    // Only the queues this process serves matter.
    jobs.sync(
        &support::db(&test),
        &system_cx(clock.clone()),
        Generation(1),
    )
    .await
    .unwrap();
    query("DELETE FROM jobs.queue WHERE name = 'media'")
        .execute(test.admin())
        .await
        .unwrap();
    jobs.check_queues(&support::db(&test), &["default", "llm"])
        .await
        .unwrap();
    let e = jobs
        .check_queues(&support::db(&test), &["media"])
        .await
        .unwrap_err();
    assert!(matches!(e, JobsError::NotReconciled { missing } if missing == ["media"]));
    let e = jobs
        .check_queues(&support::db(&test), &["nope"])
        .await
        .unwrap_err();
    assert!(matches!(e, JobsError::UnknownQueue(_)));
}
