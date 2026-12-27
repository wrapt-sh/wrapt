//! The project backfill and the adoption report of Campaigns (ADR-0112, PJ6 T2): batched, resumable,
//! idempotent, only `project_id` changes, and the gate's counts follow the data.

use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use uuid::Uuid;
use wrapt_campaigns::{CampaignsAdoption, CampaignsProjectBackfill};
use wrapt_projects_api::{DEFAULT_PROJECT_ID, ModuleAdoption};

use crate::support::{Fx, create, member};

const HASHES: [&str; 2] = [
    "SELECT md5(coalesce(string_agg((to_jsonb(t) - 'project_id')::text, '|' ORDER BY (to_jsonb(t) - 'project_id')::text), '')) FROM campaigns.campaign t",
    "SELECT md5(coalesce(string_agg((to_jsonb(t) - 'project_id')::text, '|' ORDER BY (to_jsonb(t) - 'project_id')::text), '')) FROM graph.entity t WHERE module = 'campaigns'",
];

const NOT_IN_DEFAULT: [&str; 2] = [
    "SELECT count(*) FROM campaigns.campaign WHERE project_id IS DISTINCT FROM $1",
    "SELECT count(*) FROM graph.entity WHERE module = 'campaigns' AND project_id IS DISTINCT FROM $1",
];

async fn hashes(fx: &Fx) -> Vec<String> {
    let mut out = Vec::new();
    for sql in HASHES {
        out.push(
            sqlx::query_scalar(sql)
                .fetch_one(fx.test.admin())
                .await
                .unwrap(),
        );
    }
    out
}

async fn seed(fx: &Fx) {
    for name in [
        "Spring Webinar",
        "Autumn Ads",
        "Winter Posts",
        "Summer Talks",
        "Harbor Event",
    ] {
        fx.service
            .create(
                &fx.cx(member(1)),
                create(json!({"name": name, "type": "webinar"})),
            )
            .await
            .unwrap();
    }
    // Rows written before projects existed have no project, in the table and in the graph.
    // pre-contract shape: the job still serves held tables and resumability.
    sqlx::raw_sql(
        "ALTER TABLE campaigns.campaign ALTER COLUMN project_id DROP NOT NULL; \
         UPDATE campaigns.campaign SET project_id = NULL; \
         UPDATE graph.entity SET project_id = NULL WHERE module = 'campaigns'",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
}

fn parts(fx: &Fx) -> (CampaignsProjectBackfill, CampaignsAdoption) {
    (
        CampaignsProjectBackfill::new(fx.test.db().clone(), fx.graph.clone()),
        CampaignsAdoption::new(fx.test.db().clone(), fx.graph.clone(), fx.clock.clone()),
    )
}

#[tokio::test]
async fn the_backfill_is_batched_resumable_idempotent_and_changes_only_the_project() {
    let fx = Fx::new().await;
    seed(&fx).await;
    let (backfill, adoption) = parts(&fx);
    let cx = fx.cx(member(1));
    let cx = wrapt_core::Ctx::system("campaigns.tests", cx.clock().clone());

    assert_eq!(adoption.module(), "campaigns");
    assert!(adoption.count_unscoped().await.unwrap() > 0);
    assert!(!adoption.project_adopted().await.unwrap());
    let before = hashes(&fx).await;

    // Interrupted after two batches of two: not done, work remains.
    let calls = AtomicUsize::new(0);
    let first = backfill
        .backfill(&cx, 2, || calls.fetch_add(1, Ordering::SeqCst) >= 2)
        .await
        .unwrap();
    assert!(!first.done);
    assert_eq!(first.rows, 4);
    assert!(adoption.count_unscoped().await.unwrap() > 0);
    assert!(!adoption.project_adopted().await.unwrap());

    let second = backfill.backfill(&cx, 2, || false).await.unwrap();
    assert!(second.done);
    assert_eq!(second.rows, 1);
    assert_eq!(second.entities, 5);
    for sql in NOT_IN_DEFAULT {
        let n: i64 = sqlx::query_scalar(sql)
            .bind(DEFAULT_PROJECT_ID)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
        assert_eq!(n, 0, "{sql}");
    }
    assert_eq!(adoption.count_unscoped().await.unwrap(), 0);
    assert!(adoption.project_adopted().await.unwrap());

    let third = backfill.backfill(&cx, 2, || false).await.unwrap();
    assert_eq!((third.rows, third.entities, third.done), (0, 0, true));
    assert_eq!(hashes(&fx).await, before);
}

#[tokio::test]
async fn a_null_introduced_later_is_counted_and_the_report_turns_back() {
    let fx = Fx::new().await;
    seed(&fx).await;
    let (backfill, adoption) = parts(&fx);
    let cx = wrapt_core::Ctx::system("campaigns.tests", fx.clock.clone());
    backfill.backfill(&cx, 0, || false).await.unwrap();
    assert!(adoption.project_adopted().await.unwrap());

    sqlx::query("UPDATE campaigns.campaign SET project_id = NULL WHERE number = 1")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(adoption.count_unscoped().await.unwrap(), 1);
    assert!(!adoption.project_adopted().await.unwrap());
    backfill.backfill(&cx, 0, || false).await.unwrap();

    let entity: Uuid =
        sqlx::query_scalar("SELECT id FROM graph.entity WHERE module = 'campaigns' LIMIT 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    sqlx::query("UPDATE graph.entity SET project_id = NULL WHERE id = $1")
        .bind(entity)
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(adoption.count_unscoped().await.unwrap(), 1);
}
