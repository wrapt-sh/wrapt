//! The activity project backfill (ADR-0112, PJ1b decision 16): rows take their subject's project,
//! only null copies are written, a rerun changes nothing, and `remaining` counts what is still
//! assignable. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::HashMap;
use std::sync::Arc;

use sqlx::query_scalar;
use support::{big_db, ctx};
use uuid::Uuid;
use wrapt_events::project_backfill::{ActivityProjectBackfill, ProjectLookup};
use wrapt_testkit::TestDb;

const INSERT: &str = "INSERT INTO events.activity (id, event_id, occurred_at, subject_id, \
     subject_ref, related_ids, actor, actor_user_id, kind, data, summary, notable, coalesce_key, \
     visibility, acl_principals, data_class, data_classes, project_id) \
     VALUES ($1, $2, now(), $3, 'WG-1', $4, '{}'::jsonb, $5, 'widgets.widget.created', \
     '{}'::jsonb, 'Created', false, NULL, 'org', $6, NULL, $7, $8)";

async fn row(t: &TestDb, subject: Uuid, project: Option<Uuid>) {
    sqlx::query(INSERT)
        .bind(Uuid::now_v7())
        .bind(Uuid::now_v7())
        .bind(subject)
        .bind(Vec::<Uuid>::new())
        .bind(Uuid::now_v7())
        .bind(Vec::<Uuid>::new())
        .bind(Vec::<String>::new())
        .bind(project)
        .execute(t.admin())
        .await
        .unwrap();
}

async fn projects(t: &TestDb) -> Vec<(Uuid, Option<Uuid>)> {
    sqlx::query_as("SELECT subject_id, project_id FROM events.activity ORDER BY subject_id")
        .fetch_all(t.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn rows_take_the_subjects_project_idempotently() {
    let t = TestDb::new().await.unwrap();
    let (a, b, none) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
    let (pa, existing) = (Uuid::from_u128(0xa0), Uuid::from_u128(0xb0));
    row(&t, a, None).await;
    row(&t, a, None).await;
    // already stamped by the writer: never overwritten, even if the graph says otherwise
    row(&t, b, Some(existing)).await;
    row(&t, none, None).await;
    let known: HashMap<Uuid, Option<Uuid>> =
        HashMap::from([(a, Some(pa)), (b, Some(pa)), (none, None)]);
    let lookup: ProjectLookup = Arc::new(move |_, ids| {
        let out: HashMap<_, _> = ids
            .iter()
            .filter_map(|id| known.get(id).map(|p| (*id, *p)))
            .collect();
        Box::pin(async move { Ok(out) })
    });
    let job = ActivityProjectBackfill::new(big_db(&t, 4), lookup);
    let cx = ctx();
    assert_eq!(job.remaining(&cx).await.unwrap(), 2, "two rows of `a`");
    // resumable: after the last subject there is nothing
    assert_eq!(
        job.backfill_batch(&cx, Some(none)).await.unwrap().last,
        None
    );
    let (written, resume) = job.backfill(&cx, None, || false).await.unwrap();
    assert_eq!((written, resume), (2, None));
    assert_eq!(
        projects(&t).await,
        vec![
            (a, Some(pa)),
            (a, Some(pa)),
            (b, Some(existing)),
            (none, None)
        ]
    );
    assert_eq!(job.remaining(&cx).await.unwrap(), 0);
    assert_eq!(job.backfill(&cx, None, || false).await.unwrap().0, 0);
    let nulls: i64 = query_scalar("SELECT count(*) FROM events.activity WHERE project_id IS NULL")
        .fetch_one(t.admin())
        .await
        .unwrap();
    assert_eq!(nulls, 1, "the subject with no project stays null");
}
