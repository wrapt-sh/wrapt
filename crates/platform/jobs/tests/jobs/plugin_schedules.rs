//! Schedules of an installed plugin: this binary does not have their job kinds, keeps the
//! schedules through its own reconcile and queues their jobs for the plugin's program.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::{Value, json};
use wrapt_core::Ctx;
use wrapt_jobs::{Generation, Jobs, JobsError, PluginKind, SchedulerConfig};
use wrapt_plugin_db::plugins::{PluginRights, register, unregister};

use crate::support::sched::{SEnv, senv};
use crate::support::{builder, system_cx};

const KIND: &str = "tasks.due";

/// The plugin `tasks` with one job kind, and its schedule for every minute.
async fn plugin(env: &SEnv, queue: Option<&str>) {
    let mut tx = env.admin().begin().await.unwrap();
    let rights = PluginRights {
        id: "tasks".to_owned(),
        login: None,
        foundation: false,
        modules: vec!["tasks".to_owned()],
        prefixes: Vec::new(),
        namespaces: Vec::new(),
        link_kinds: Vec::new(),
        shared_link_kinds: Vec::new(),
        events: Vec::new(),
        jobs: vec![KIND.to_owned()],
        queues: vec!["tasks".to_owned()],
    };
    register(&mut tx, &rights, &[]).await.unwrap();
    sqlx::query(
        "INSERT INTO jobs.queue (name, max_concurrency, updated_at) VALUES ('tasks', 4, now())",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO jobs.schedule (id, name, source, cron, timezone, kind, args, queue, misfire, \
         overlap, next_run_at, next_fire_local, actor, created_at, updated_at) \
         VALUES (gen_random_uuid(), 'tasks.due', 'static', '* * * * *', 'UTC', $1, '{\"n\": 1}', $2, \
         'run_once', 'skip', '2026-03-01T10:01:00Z', '2026-03-01T10:01:00', '{}', now(), now())",
    )
    .bind(KIND)
    .bind(queue)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

async fn enabled(env: &SEnv) -> bool {
    sqlx::query_scalar("SELECT enabled FROM jobs.schedule WHERE name = 'tasks.due'")
        .fetch_one(env.admin())
        .await
        .unwrap()
}

async fn sync(env: &SEnv, generation: u64) {
    let cx = system_cx(env.clock.clone());
    env.jobs
        .sync(&env.db, &cx, Generation(generation))
        .await
        .unwrap();
}

async fn queued(env: &SEnv) -> Vec<(String, String, Value, i64)> {
    sqlx::query_as("SELECT kind, queue, args, max_attempts FROM jobs.job")
        .fetch_all(env.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_reconcile_keeps_a_plugins_schedule_until_the_plugin_is_gone() {
    let env = senv("2026-03-01T10:00:30Z", vec![]).await;
    plugin(&env, Some("tasks")).await;
    sync(&env, 2).await;
    assert!(enabled(&env).await);

    let mut tx = env.admin().begin().await.unwrap();
    unregister(&mut tx, "tasks").await.unwrap();
    tx.commit().await.unwrap();
    sync(&env, 3).await;
    assert!(!enabled(&env).await);
}

#[tokio::test]
async fn a_plugins_schedule_queues_its_job_for_the_plugins_program() {
    let env = senv("2026-03-01T10:01:05Z", vec![]).await;
    plugin(&env, Some("tasks")).await;
    let report = env.scheduler().tick().await.unwrap();
    assert_eq!((report.fired, report.failed), (1, 0));
    let job = (KIND.to_owned(), "tasks".to_owned(), json!({"n": 1}), 20);
    assert_eq!(queued(&env).await, [job]);
    // It is not due again before the next minute.
    assert_eq!(env.scheduler().tick().await.unwrap().fired, 0);
}

#[tokio::test]
async fn a_plugins_schedule_rests_while_the_plugin_is_disabled() {
    let env = senv("2026-03-01T10:01:05Z", vec![]).await;
    plugin(&env, Some("tasks")).await;
    let jobs: Jobs = builder(env.clock.clone())
        .kind_gate(Arc::new(|kind| !kind.starts_with("tasks.")))
        .build()
        .unwrap();
    // What the server knows from the plugin's description changes nothing.
    jobs.set_plugin_kinds(vec![PluginKind {
        kind: KIND.to_owned(),
        queue: "tasks".to_owned(),
        max_attempts: 20,
    }]);
    let cx: Ctx = system_cx(env.clock.clone());
    let scheduler = jobs.scheduler(env.db.clone(), cx, SchedulerConfig::default());
    assert_eq!(scheduler.tick().await.unwrap().fired, 0);
    assert!(queued(&env).await.is_empty());
}

#[tokio::test]
async fn a_plugins_schedule_without_a_queue_is_reported_and_skipped() {
    let env = senv("2026-03-01T10:01:05Z", vec![]).await;
    plugin(&env, None).await;
    let report = env.scheduler().tick().await.unwrap();
    assert_eq!((report.fired, report.failed), (0, 1));
    assert!(queued(&env).await.is_empty());
}

#[tokio::test]
async fn the_queues_of_plugins_are_held_apart_from_those_of_the_server() {
    let env = senv("2026-03-01T10:00:30Z", vec![]).await;
    plugin(&env, Some("tasks")).await;
    let (jobs, db, cx) = (&env.jobs, &env.db, &system_cx(env.clock.clone()));
    let held = async || jobs.plugin_queues(db, cx).await.unwrap();
    assert_eq!(held().await, [("tasks".to_owned(), false)]);
    jobs.hold_plugin_queue(db, cx, "tasks", true).await.unwrap();
    assert_eq!(held().await, [("tasks".to_owned(), true)]);
    jobs.hold_plugin_queue(db, cx, "tasks", false)
        .await
        .unwrap();
    assert_eq!(held().await, [("tasks".to_owned(), false)]);
    let own = jobs.queues()[0].name;
    for other in [own, "nope"] {
        let refused = jobs.hold_plugin_queue(db, cx, other, true).await;
        assert!(matches!(refused, Err(JobsError::UnknownQueue(q)) if q == other));
    }
}
