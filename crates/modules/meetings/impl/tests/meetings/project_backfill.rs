//! `meetings.project_backfill` and `MeetingsAdoption` (ADR-0112, PJ4 T6).

use serde_json::json;
use sqlx::query_scalar;
use uuid::Uuid;
use wrapt_graph::{Acl, NewEntity};
use wrapt_meetings::{LateMeetings, MeetingsAdoption, PROJECT_BACKFILL_KIND};
use wrapt_projects_api::{DEFAULT_PROJECT_ID, ModuleAdoption};

use super::support::Fx;

/// A pre-projects meeting: its row and its graph entity both have no project, as the previous
/// binary wrote them.
async fn legacy_meeting(f: &Fx, number: i64) -> Uuid {
    let id = Uuid::now_v7();
    // pre-contract shape: the job still serves held tables and resumability.
    sqlx::query("ALTER TABLE meetings.meeting ALTER COLUMN project_id DROP NOT NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    let cx = f.cx();
    let mut tx = wrapt_db::Tx::begin(&f.deps.db, wrapt_meetings::SCHEMA, &cx)
        .await
        .unwrap();
    f.graph
        .register_entity(
            &mut tx,
            NewEntity {
                id,
                prefix: wrapt_meetings_api::PREFIX,
                title: "Old meeting".to_owned(),
                chip_state: None,
                acl: Acl::org(),
            },
        )
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO meetings.meeting \
         (id, number, title, created_from, created_by, updated_by, created_via, updated_via) \
         VALUES ($1, $2, 'Old meeting', 'granola', '00000000-0000-7000-8000-000000000001', \
                 '00000000-0000-7000-8000-000000000001', '{}', '{}')",
    )
    .bind(id)
    .bind(number + 1_000)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    id
}

async fn nulls(f: &Fx) -> i64 {
    query_scalar(
        "SELECT (SELECT count(*) FROM meetings.meeting WHERE project_id IS NULL) \
              + (SELECT count(*) FROM meetings.series WHERE project_id IS NULL) \
              + (SELECT count(*) FROM graph.entity WHERE module = 'meetings' AND project_id IS NULL)",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap()
}

async fn run(f: &Fx) {
    f.enqueue(PROJECT_BACKFILL_KIND, json!({})).await;
    f.drain_jobs_now().await;
}

#[tokio::test]
async fn the_backfill_sets_default_on_meetings_series_and_entities_and_is_idempotent() {
    let f = Fx::new().await;
    let (a, b) = (legacy_meeting(&f, 1).await, legacy_meeting(&f, 2).await);
    // pre-contract shape: `series` is NOT NULL since PJ8b, the job still serves it.
    sqlx::query("ALTER TABLE meetings.series ALTER COLUMN project_id DROP NOT NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("INSERT INTO meetings.series (id, ical_uid) VALUES ($1, 'uid-legacy')")
        .bind(Uuid::now_v7())
        .execute(f.test.admin())
        .await
        .unwrap();
    assert_eq!(nulls(&f).await, 5);
    run(&f).await;
    assert_eq!(nulls(&f).await, 0);
    for id in [a, b] {
        let p: Option<Uuid> = query_scalar("SELECT project_id FROM meetings.meeting WHERE id = $1")
            .bind(id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
        assert_eq!(p, Some(DEFAULT_PROJECT_ID));
    }
    // A second run changes nothing: a row that already has a project keeps it.
    let other = Uuid::now_v7();
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, 'beta', 'beta')")
        .bind(other)
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE meetings.meeting SET project_id = $2 WHERE id = $1")
        .bind(a)
        .bind(other)
        .execute(f.test.admin())
        .await
        .unwrap();
    run(&f).await;
    let p: Option<Uuid> = query_scalar("SELECT project_id FROM meetings.meeting WHERE id = $1")
        .bind(a)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(p, Some(other));
}

#[tokio::test]
async fn adoption_counts_unscoped_rows_and_reports_adopted_once_none_is_left() {
    let f = Fx::new().await;
    let late = LateMeetings::new();
    late.set(f.deps.clone());
    let adoption = MeetingsAdoption::new(late);
    assert_eq!(adoption.module(), "meetings");
    legacy_meeting(&f, 1).await;
    assert_eq!(adoption.count_unscoped().await.unwrap(), 1);
    run(&f).await;
    assert_eq!(adoption.count_unscoped().await.unwrap(), 0);
    // The Tasks side is wired (FU1) and no row is unscoped: Meetings is adopted.
    assert!(adoption.project_adopted().await.unwrap());
}

#[tokio::test]
async fn adoption_before_the_app_starts_is_an_error_not_a_yes() {
    let adoption = MeetingsAdoption::new(LateMeetings::new());
    assert!(adoption.count_unscoped().await.is_err());
    assert!(adoption.project_adopted().await.is_err());
}
