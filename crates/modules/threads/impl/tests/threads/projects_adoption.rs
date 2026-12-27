//! Threads adopts platform projects (PJ5 T1 and T2): the expand migration, the backfills and the
//! job that runs them (ADR-0112 "Absorbing the Threads projects"). PJ8e dropped the N-1 trigger
//! and the old `project_id` column: an insert with no project is refused.

use sqlx::Row;
use uuid::Uuid;
use wrapt_projects_api::DEFAULT_PROJECT_ID;
use wrapt_threads::migrate_projects::{self, BATCH};

use super::support::{Fx, user};

const SECOND: Uuid = Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_de02);

/// Thread rows with no platform project, as they were before the migration (the column is made
/// nullable again, so the rows are what the backfill finds; no trigger stamps them since PJ8e).
async fn legacy_threads(fx: &Fx, from: i64, count: i64) -> Vec<Uuid> {
    // pre-contract shape: the job still serves held tables and resumability.
    sqlx::query("ALTER TABLE threads.thread ALTER COLUMN platform_project_id DROP NOT NULL")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let mut conn = fx.test.admin().acquire().await.unwrap();
    let mut ids = Vec::new();
    for n in from..from + count {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO threads.thread (id, number, created_by, updated_by, created_via, updated_via,
                title, owner_id, status, agent, model)
             VALUES ($1, $2, $3, $3, '{}', '{}', $4, $3, 'queued', 'claude', 'claude-opus-5-5')",
        )
        .bind(id)
        .bind(n)
        .bind(user(1).as_uuid())
        .bind(format!("Legacy {n}"))
        .execute(&mut *conn)
        .await
        .unwrap();
        ids.push(id);
    }
    ids
}

async fn platform_project(fx: &Fx, id: Uuid) -> Option<Uuid> {
    sqlx::query_scalar("SELECT platform_project_id FROM threads.thread WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn thread_numbers(fx: &Fx) -> Vec<i64> {
    sqlx::query_scalar("SELECT number FROM threads.thread ORDER BY number")
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
}

// ---- T1: the expand migration ----

#[tokio::test]
async fn an_insert_with_no_project_is_refused_now_that_the_trigger_is_gone() {
    let fx = Fx::new().await;
    // What the PJ2-era binary ran: no `platform_project_id`. PJ8e dropped the trigger that gave
    // such a row the first project, so the NOT NULL column refuses it.
    let error = sqlx::query(
        "INSERT INTO threads.thread (id, number, created_by, updated_by, created_via, updated_via,
            title, owner_id, status, agent, model)
         VALUES ($1, 1, $2, $2, '{}', '{}', 'T', $2, 'queued', 'claude', 'claude-opus-5-5')",
    )
    .bind(Uuid::now_v7())
    .bind(user(1).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap_err();
    assert_eq!(
        sqlx::error::DatabaseError::code(error.as_database_error().unwrap()).as_deref(),
        Some("23502"),
        "{error}"
    );
}

#[tokio::test]
async fn an_insert_keeps_its_project_and_the_pj8d_read_works_without_the_old_column() {
    let fx = Fx::new().await;
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, 'halcyon', 'Halcyon')")
        .bind(SECOND)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.thread (id, number, created_by, updated_by, created_via, updated_via,
            title, owner_id, status, agent, model, platform_project_id)
         VALUES ($1, 1, $2, $2, '{}', '{}', 'T', $2, 'queued', 'claude', 'claude-opus-5-5', $3)",
    )
    .bind(id)
    .bind(user(1).as_uuid())
    .bind(SECOND)
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(platform_project(&fx, id).await, Some(SECOND));
    // The previous release's (PJ8d) read: its columns, with no old `project_id`.
    let row = sqlx::query(
        "SELECT id, number, title, platform_project_id, owner_id, status FROM threads.thread WHERE id = $1",
    )
    .bind(id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(row.get::<i64, _>("number"), 1);
    assert_eq!(
        row.get::<Option<Uuid>, _>("platform_project_id"),
        Some(SECOND)
    );
    // An unknown project is refused by the (validated) foreign key.
    let bad = sqlx::query("UPDATE threads.thread SET platform_project_id = $2 WHERE id = $1")
        .bind(id)
        .bind(Uuid::now_v7())
        .execute(fx.test.admin())
        .await;
    assert!(bad.is_err(), "the foreign key refuses an unknown project");
}

#[tokio::test]
async fn the_expand_objects_exist_and_the_foreign_key_is_validated() {
    let fx = Fx::new().await;
    let valid: bool = sqlx::query_scalar(
        "SELECT convalidated FROM pg_constraint WHERE conname = 'thread_platform_project_fk'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(valid);
    let idx: String = sqlx::query_scalar(
        "SELECT indexdef FROM pg_indexes
         WHERE schemaname = 'threads' AND indexname = 'thread_platform_project_idx'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(
        idx.contains("WHERE (platform_project_id IS NOT NULL)"),
        "{idx}"
    );
    for table in [
        "project_skillset",
        "project_skillset_setting",
        "migration_state",
    ] {
        let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM threads.{table}"
        )))
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        assert_eq!(n, 0, "{table}");
    }
    // The setting defaults: builtins on, version 1.
    sqlx::query("INSERT INTO threads.project_skillset_setting (platform_project_id) VALUES ($1)")
        .bind(DEFAULT_PROJECT_ID)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let row = sqlx::query("SELECT include_builtins, version FROM threads.project_skillset_setting")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert!(row.get::<bool, _>("include_builtins"));
    assert_eq!(row.get::<i64, _>("version"), 1);
    // The marker is running or done only.
    assert!(
        sqlx::query("INSERT INTO threads.migration_state (key, state) VALUES ('x_y', 'paused')")
            .execute(fx.test.admin())
            .await
            .is_err()
    );
}

// ---- T1: the backfills ----

#[tokio::test]
async fn the_thread_backfill_fills_nulls_in_batches_and_is_idempotent() {
    let fx = Fx::new().await;
    let ids = legacy_threads(&fx, 1, 7).await;
    for id in &ids {
        assert_eq!(platform_project(&fx, *id).await, None);
    }
    let before = thread_numbers(&fx).await;
    assert_eq!(migrate_projects::count_unscoped(&fx.deps).await.unwrap(), 7);
    // Batches of three: 3 + 3 + 1.
    assert_eq!(
        migrate_projects::backfill_threads(&fx.deps, 3)
            .await
            .unwrap(),
        7
    );
    for id in &ids {
        assert_eq!(platform_project(&fx, *id).await, Some(DEFAULT_PROJECT_ID));
    }
    assert_eq!(
        migrate_projects::backfill_threads(&fx.deps, 3)
            .await
            .unwrap(),
        0
    );
    // The rows and their numbers are untouched by the backfill.
    assert_eq!(thread_numbers(&fx).await, before);
    assert_eq!(migrate_projects::count_unscoped(&fx.deps).await.unwrap(), 0);
    assert_eq!(BATCH, 2_000);
}

#[tokio::test]
async fn a_stopped_backfill_continues_where_it_left_off() {
    let fx = Fx::new().await;
    let ids = legacy_threads(&fx, 1, 5).await;
    // A run that stopped after two rows: the rest are still null and a second call finishes them.
    sqlx::query("UPDATE threads.thread SET platform_project_id = $1 WHERE id = ANY($2)")
        .bind(DEFAULT_PROJECT_ID)
        .bind(&ids[..2])
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        migrate_projects::backfill_threads(&fx.deps, 2)
            .await
            .unwrap(),
        3
    );
}

#[tokio::test]
async fn the_graph_backfill_covers_thread_entities_only_and_keeps_counts_and_keys() {
    let fx = Fx::new().await;
    fx.start("Fictional goal").await;
    let other = fx.entity("T", 205, "A task", "org", &[], None).await;
    sqlx::query("UPDATE graph.entity SET project_id = NULL")
        .execute(fx.test.admin())
        .await
        .unwrap();
    async fn keys(fx: &Fx) -> Vec<(String, i64)> {
        sqlx::query("SELECT prefix, number FROM graph.entity ORDER BY prefix, number")
            .fetch_all(fx.test.admin())
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get::<String, _>(0), r.get::<i64, _>(1)))
            .collect()
    }
    async fn project_of(fx: &Fx, module: &str) -> Option<Uuid> {
        sqlx::query_scalar::<_, Option<Uuid>>(
            "SELECT project_id FROM graph.entity WHERE module = $1",
        )
        .bind(module)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
    }
    let before = keys(&fx).await;
    // Threads' own count ignores the other module's unscoped entity.
    assert_eq!(migrate_projects::count_unscoped(&fx.deps).await.unwrap(), 1);
    assert_eq!(
        migrate_projects::backfill_graph(&fx.deps, 1).await.unwrap(),
        1
    );
    assert_eq!(project_of(&fx, "threads").await, Some(DEFAULT_PROJECT_ID));
    assert_eq!(
        project_of(&fx, "tasks").await,
        None,
        "another module's rows are left to its own job"
    );
    let _ = other;
    assert_eq!(migrate_projects::count_unscoped(&fx.deps).await.unwrap(), 0);
    assert_eq!(keys(&fx).await, before);
}

// ---- T2: the job ----

#[tokio::test]
async fn the_job_backfills_binds_grants_and_is_registered_as_a_schedule() {
    let fx = Fx::new().await;
    let ids = legacy_threads(&fx, 1, 3).await;
    migrate_projects::run(&fx.deps).await.unwrap();
    for id in &ids {
        assert_eq!(platform_project(&fx, *id).await, Some(DEFAULT_PROJECT_ID));
    }
    // The kind keeps its historical name; the schedule is unchanged (PJ8f).
    let (spec, _) = wrapt_threads::projects_merge_job(fx.deps.clone());
    assert_eq!(spec.kind, wrapt_threads::PROJECTS_MERGE_KIND);
    assert_eq!(spec.kind, "threads.projects_merge");
    let schedule = wrapt_threads::projects_merge_schedule();
    assert_eq!(schedule.kind, spec.kind);
    assert_eq!(schedule.cron, "* * * * *");
}

#[tokio::test]
async fn the_threads_role_inserts_with_the_column_and_is_refused_without_it() {
    let fx = Fx::new().await;
    let mut tx = fx.tx().await;
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.thread (id, number, created_by, updated_by, created_via, updated_via,
            title, owner_id, status, agent, model, platform_project_id)
         VALUES ($1, 1, $2, $2, '{}', '{}', 'T', $2, 'queued', 'claude', 'claude-opus-5-5', $3)",
    )
    .bind(id)
    .bind(user(1).as_uuid())
    .bind(DEFAULT_PROJECT_ID)
    .execute(&mut *tx)
    .await
    .unwrap();
    let got: Option<Uuid> =
        sqlx::query_scalar("SELECT platform_project_id FROM threads.thread WHERE id = $1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(got, Some(DEFAULT_PROJECT_ID));
    tx.rollback().await.unwrap();

    // Without the column the role's insert is refused (no trigger, NOT NULL).
    let mut tx = fx.tx().await;
    let error = sqlx::query(
        "INSERT INTO threads.thread (id, number, created_by, updated_by, created_via, updated_via,
            title, owner_id, status, agent, model)
         VALUES ($1, 2, $2, $2, '{}', '{}', 'T', $2, 'queued', 'claude', 'claude-opus-5-5')",
    )
    .bind(Uuid::now_v7())
    .bind(user(1).as_uuid())
    .execute(&mut *tx)
    .await
    .unwrap_err();
    assert_eq!(
        sqlx::error::DatabaseError::code(error.as_database_error().unwrap()).as_deref(),
        Some("23502"),
        "{error}"
    );
}
