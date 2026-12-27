//! PJ3 T7 (ADR-0112, plan decisions 10 and 12): the Notes project backfill and its report to the
//! rollout gate.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_notes::{NotesAdoption, NotesProjectBackfill};
use wrapt_projects_api::{DEFAULT_PROJECT_ID, ModuleAdoption};

use crate::support::pages::create;
use crate::support::{ADMIN, Fx};

/// Spaces in two projects, pages in them; returns the beta space id.
async fn seed(f: &Fx, pages: usize) -> Uuid {
    let beta = f.add_project("beta", "Beta").await;
    let cx = f.cx_of(ADMIN).await;
    let space = f.workspace("Fictional backfill").await;
    for n in 0..pages {
        f.service
            .create(&cx, create(&space, None, &format!("Fictional page {n}")))
            .await
            .unwrap();
    }
    beta
}

/// Makes the rows look as they did before the columns existed.
async fn unscope(f: &Fx) {
    for sql in [
        // pre-contract shape: the job still serves held tables and resumability.
        "ALTER TABLE notes.note ALTER COLUMN project_id DROP NOT NULL",
        "ALTER TABLE notes.space ALTER COLUMN project_id DROP NOT NULL",
        "UPDATE notes.note SET project_id = NULL",
        "UPDATE notes.space SET project_id = NULL",
        "UPDATE graph.entity SET project_id = NULL WHERE module = 'notes'",
    ] {
        sqlx::query(sql).execute(f.test.admin()).await.unwrap();
    }
}

async fn fingerprint(f: &Fx) -> Vec<(String, i64, String)> {
    sqlx::query_as("SELECT number::text, version, title FROM notes.note ORDER BY number")
        .fetch_all(f.test.admin())
        .await
        .unwrap()
}

async fn nulls(f: &Fx) -> i64 {
    NotesAdoption::bound(&f.deps)
        .count_unscoped()
        .await
        .unwrap()
}

#[tokio::test]
async fn the_backfill_is_resumable_and_idempotent_with_small_batches() {
    let f = Fx::new().await;
    seed(&f, 7).await;
    unscope(&f).await;
    let before = fingerprint(&f).await;
    let cx = f.cx_of(ADMIN).await;
    let unscoped = nulls(&f).await;
    assert!(
        unscoped >= 16,
        "spaces, pages and graph rows wait: {unscoped}"
    );

    let job = NotesProjectBackfill::new(f.test.db().clone(), f.graph.clone()).with_batch(3);
    let calls = std::cell::Cell::new(0);
    let partial = job
        .backfill(&cx, || {
            calls.set(calls.get() + 1);
            calls.get() > 2
        })
        .await
        .unwrap();
    assert!(partial > 0 && nulls(&f).await > 0, "partial progress");

    let rest = job.backfill(&cx, || false).await.unwrap();
    assert_eq!(partial + rest, unscoped.cast_unsigned());
    assert_eq!(nulls(&f).await, 0);
    assert_eq!(fingerprint(&f).await, before, "keys and versions unchanged");
    let wrong: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM notes.note WHERE project_id IS DISTINCT FROM $1)
              + (SELECT count(*) FROM notes.space WHERE project_id IS DISTINCT FROM $1)",
    )
    .bind(DEFAULT_PROJECT_ID)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(wrong, 0);
    let graph: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM graph.entity WHERE module = 'notes' AND project_id = $1",
    )
    .bind(DEFAULT_PROJECT_ID)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert!(graph >= 8, "pages and the space are in the graph: {graph}");

    assert_eq!(job.backfill(&cx, || false).await.unwrap(), 0);
    assert_eq!(fingerprint(&f).await, before);
}

#[tokio::test]
async fn a_page_copies_its_spaces_project() {
    let f = Fx::new().await;
    let beta = seed(&f, 1).await;
    let cx = f.cx_of(ADMIN).await;
    let in_beta = f
        .service
        .create_space(
            &cx,
            wrapt_notes_api::CreateSpace {
                name: "Fictional beta".to_owned(),
                icon: None,
                kind: wrapt_notes_api::SpaceKind::Workspace,
                default_role: None,
                default_agent_policy: None,
                project: Some("beta".to_owned()),
            },
        )
        .await
        .unwrap();
    let page = f
        .service
        .create(&cx, create(&in_beta, None, "Beta page"))
        .await
        .unwrap();
    // The page lost its project, the space did not: the page takes the space's.
    // pre-contract shape: the job still serves held tables and resumability.
    sqlx::query("ALTER TABLE notes.note ALTER COLUMN project_id DROP NOT NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE notes.note SET project_id = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    NotesProjectBackfill::new(f.test.db().clone(), f.graph.clone())
        .backfill(&cx, || false)
        .await
        .unwrap();
    let got: Option<Uuid> = sqlx::query_scalar("SELECT project_id FROM notes.note WHERE id = $1")
        .bind(page.id.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(got, Some(beta));
    let first: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.note WHERE project_id = $1")
        .bind(DEFAULT_PROJECT_ID)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(first, 1, "the other page took the first project's");
}

#[tokio::test]
async fn adoption_reports_nulls_and_adopts_when_none_remain() {
    let f = Fx::new().await;
    seed(&f, 2).await;
    let adoption = NotesAdoption::bound(&f.deps);
    assert_eq!(adoption.module(), "notes");
    assert_eq!(adoption.count_unscoped().await.unwrap(), 0);
    assert!(adoption.project_adopted().await.unwrap());

    unscope(&f).await;
    assert!(adoption.count_unscoped().await.unwrap() > 0);
    assert!(!adoption.project_adopted().await.unwrap());

    NotesProjectBackfill::new(f.test.db().clone(), f.graph.clone())
        .backfill(&f.cx_of(ADMIN).await, || false)
        .await
        .unwrap();
    assert!(adoption.project_adopted().await.unwrap());
    // Only a graph row without a project also counts.
    sqlx::query(
        "UPDATE graph.entity SET project_id = NULL WHERE module = 'notes' AND prefix = 'N' AND number = 1",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    assert_eq!(adoption.count_unscoped().await.unwrap(), 1);
    assert!(!adoption.project_adopted().await.unwrap());
}

#[tokio::test]
async fn the_job_kind_runs_the_backfill() {
    use wrapt_jobs::JobDraft;
    use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};
    let f = Fx::new().await;
    seed(&f, 2).await;
    unscope(&f).await;
    let cx = wrapt_core::Ctx::system("notes.tests.jobs", f.clock.clone());
    let mut tx = wrapt_db::Tx::begin(f.test.db(), wrapt_notes::SCHEMA, &cx)
        .await
        .unwrap();
    f.jobs
        .enqueue(
            &mut tx,
            JobDraft::new("notes.project_backfill", &serde_json::json!({})),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let report = drain_until_idle(
        &f.jobs,
        f.test.db(),
        DrainOptions::new().with_clock(f.clock.clone()),
    )
    .await
    .unwrap();
    assert_eq!(
        (report.completed, report.retried, report.discarded),
        (1, 0, 0),
        "{report:?}"
    );
    assert_eq!(nulls(&f).await, 0);
}
