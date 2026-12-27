//! Reindex jobs and backfill metadata.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;
use wrapt_search::{BackfillMode, Providers};
#[tokio::test]
async fn statuses_and_reindex_arguments() {
    let e = support::env().await;
    assert!(
        Providers::empty()
            .backfill_status(&e.db, &e.cx)
            .await
            .unwrap()
            .is_empty()
    );
    sqlx::query("INSERT INTO search.backfill(kind,run_id,lease_until,run_started_at,cleanup_blocked,updated_at) VALUES('widget',$1,now()+interval '1 hour',now(),true,now())").bind(uuid::Uuid::new_v4()).execute(e.test.admin()).await.unwrap();
    let rows = Providers::empty()
        .backfill_status(&e.db, &e.cx)
        .await
        .unwrap();
    assert!(rows[0].running);
    assert!(rows[0].cleanup_blocked);
    sqlx::query("UPDATE search.backfill SET lease_until=NULL,completed_at=now()")
        .execute(e.test.admin())
        .await
        .unwrap();
    let rows = Providers::empty()
        .backfill_status(&e.db, &e.cx)
        .await
        .unwrap();
    assert!(!rows[0].running);
    assert!(rows[0].completed_at.is_some());
    let w = support::jobs::jobs_env(wrapt_search::Providers::empty()).await;
    for (mode, kinds, args) in [
        (
            BackfillMode::Full,
            Some(vec!["widget".into()]),
            serde_json::json!({"mode":"full","kinds":["widget"]}),
        ),
        (
            BackfillMode::Missing,
            None,
            serde_json::json!({"mode":"missing"}),
        ),
    ] {
        let mut tx = wrapt_db::Tx::begin(&w.env.db, wrapt_jobs::SCHEMA, &w.env.cx)
            .await
            .unwrap();
        let id = w
            .jobs
            .enqueue(&mut tx, mode.reindex_draft(kinds))
            .await
            .unwrap()
            .id();
        tx.commit().await.unwrap();
        let row = w.jobs.get(&w.env.db, &w.env.cx, id).await.unwrap();
        assert_eq!(row.kind, "search.backfill");
        assert_eq!(row.queue, "bulk");
        assert_eq!(row.args, args);
    }
}
