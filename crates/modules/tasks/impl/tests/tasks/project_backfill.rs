//! PJ3 T5 (ADR-0112, plan decisions 10 and 12): the Tasks project backfill and its report to the
//! rollout gate.

use crate::support::*;
use serde_json::json;
use sha2::{Digest, Sha256};
use wrapt_projects_api::{DEFAULT_PROJECT_ID, ModuleAdoption};
use wrapt_tasks::{TasksAdoption, TasksProjectBackfill};

async fn seed(f: &Fx, tasks: usize) {
    for n in 0..tasks {
        f.service
            .create(&f.cx(member(1)), create(&format!("Fictional task {n}")))
            .await
            .unwrap();
    }
    // A label in the first project (no trigger stamps it any more, PJ8e); the insert must succeed.
    sqlx::query("INSERT INTO tasks.label (id, name, color, created_by, project_id) SELECT gen_random_uuid(), 'legacy', '#888888', created_by, $1 FROM tasks.task LIMIT 1")
        .bind(DEFAULT_PROJECT_ID)
        .execute(f.test.admin())
        .await
        .unwrap();
}

/// Makes the rows look as they did before the columns existed. PJ8a made the columns NOT NULL;
/// the backfill job stays as the production backfill (and for resumability), so the test database
/// is put back into the pre-contract shape first.
async fn unscope(f: &Fx) {
    for sql in [
        // PJ8c (drop): the composite key on `task_type (project_id, key)` did not exist then.
        "ALTER TABLE tasks.type_field DROP CONSTRAINT type_field_type_project_fk",
        // PJ8c (types fk): the task foreign key and the primary key of `task_type` go too (a NULL
        // project cannot be a key); the plain unique index stays, as the seed's ON CONFLICT needs it.
        "ALTER TABLE tasks.task DROP CONSTRAINT task_type_key_project_fk",
        "ALTER TABLE tasks.task_type DROP CONSTRAINT task_type_project_key",
        "CREATE UNIQUE INDEX task_type_project_key ON tasks.task_type (project_id, key)",
        "ALTER TABLE tasks.task ALTER COLUMN platform_project_id DROP NOT NULL",
        "ALTER TABLE tasks.label ALTER COLUMN project_id DROP NOT NULL",
        "ALTER TABLE tasks.task_type ALTER COLUMN project_id DROP NOT NULL",
        "ALTER TABLE tasks.custom_field_def ALTER COLUMN project_id DROP NOT NULL",
        "UPDATE tasks.task SET platform_project_id = NULL",
        "UPDATE tasks.label SET project_id = NULL",
        "UPDATE tasks.task_type SET project_id = NULL",
        "UPDATE tasks.custom_field_def SET project_id = NULL",
        "UPDATE graph.entity SET project_id = NULL WHERE module = 'tasks'",
    ] {
        sqlx::query(sql).execute(f.test.admin()).await.unwrap();
    }
}

/// A hash of every task key and its version: the backfill must change nothing else.
async fn fingerprint(f: &Fx) -> (i64, String) {
    let rows: Vec<(String, i64, String)> =
        sqlx::query_as("SELECT number::text, version, title FROM tasks.task ORDER BY number")
            .fetch_all(f.test.admin())
            .await
            .unwrap();
    let mut hash = Sha256::new();
    for (key, version, title) in &rows {
        hash.update(format!("{key}|{version}|{title};"));
    }
    (rows.len() as i64, format!("{:x}", hash.finalize()))
}

async fn nulls(f: &Fx) -> i64 {
    let adoption = TasksAdoption::bound(&f.deps);
    adoption.count_unscoped().await.unwrap()
}

#[tokio::test]
async fn the_backfill_is_resumable_and_idempotent_with_small_batches() {
    let f = Fx::new().await;
    seed(&f, 7).await;
    unscope(&f).await;
    let before = fingerprint(&f).await;
    let cx = f.cx(member(1));
    let unscoped = nulls(&f).await;
    assert!(unscoped >= 14, "tasks and graph rows wait: {unscoped}");

    let job = TasksProjectBackfill::new(f.test.db().clone(), f.graph.clone()).with_batch(3);
    // Stop after the first table's first batches (cancelled flag flips), then resume.
    let calls = std::cell::Cell::new(0);
    let partial = job
        .backfill(&cx, || {
            calls.set(calls.get() + 1);
            calls.get() > 2
        })
        .await
        .unwrap();
    assert_eq!(partial, 6, "two batches of three");
    assert!(nulls(&f).await > 0);

    let rest = job.backfill(&cx, || false).await.unwrap();
    assert_eq!(partial + rest, unscoped.cast_unsigned());
    assert_eq!(nulls(&f).await, 0);
    assert_eq!(fingerprint(&f).await, before, "keys and versions unchanged");
    let wrong: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tasks.task WHERE platform_project_id IS DISTINCT FROM $1",
    )
    .bind(DEFAULT_PROJECT_ID)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(wrong, 0);
    let graph: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM graph.entity WHERE module='tasks' AND project_id = $1",
    )
    .bind(DEFAULT_PROJECT_ID)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert!(graph >= 7, "{graph}");

    // A finished backfill writes nothing.
    assert_eq!(job.backfill(&cx, || false).await.unwrap(), 0);
    assert_eq!(fingerprint(&f).await, before);
}

#[tokio::test]
async fn adoption_reports_nulls_and_adopts_when_none_remain() {
    let f = Fx::new().await;
    seed(&f, 2).await;
    let adoption = TasksAdoption::bound(&f.deps);
    assert_eq!(adoption.module(), "tasks");
    // After the PJ8a contract the migration's seed rows are scoped: nothing waits for the job.
    assert_eq!(adoption.count_unscoped().await.unwrap(), 0);
    assert!(adoption.project_adopted().await.unwrap());
    unscope(&f).await;
    assert!(adoption.count_unscoped().await.unwrap() > 0);
    assert!(!adoption.project_adopted().await.unwrap());

    // Only a graph row without a project also counts.
    TasksProjectBackfill::new(f.test.db().clone(), f.graph.clone())
        .backfill(&f.cx(member(1)), || false)
        .await
        .unwrap();
    assert!(adoption.project_adopted().await.unwrap());
    sqlx::query("UPDATE graph.entity SET project_id = NULL WHERE module = 'tasks' AND number = 1")
        .execute(f.test.admin())
        .await
        .unwrap();
    assert_eq!(adoption.count_unscoped().await.unwrap(), 1);
    assert!(!adoption.project_adopted().await.unwrap());
}

#[tokio::test]
async fn the_job_kind_runs_the_backfill() {
    let f = Fx::new().await;
    seed(&f, 2).await;
    unscope(&f).await;
    crate::support::jobs::run(&f, "tasks.project_backfill").await;
    assert_eq!(nulls(&f).await, 0);
    let _ = json!(null);
}
