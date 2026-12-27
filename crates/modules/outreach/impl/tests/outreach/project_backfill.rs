//! The project backfill of Outreach (ADR-0112, PJ6 T2): batched, resumable, idempotent, only
//! `project_id` changes. Outreach reports no adoption (it is not a switchable module), so there is
//! no gate test here.

use std::sync::atomic::{AtomicUsize, Ordering};

use uuid::Uuid;
use wrapt_outreach::OutreachProjectBackfill;
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::support::{Fx, user};

const HASHES: [&str; 3] = [
    "SELECT md5(coalesce(string_agg((to_jsonb(t) - 'project_id')::text, '|' ORDER BY (to_jsonb(t) - 'project_id')::text), '')) FROM outreach.draft t",
    "SELECT md5(coalesce(string_agg((to_jsonb(t) - 'project_id')::text, '|' ORDER BY (to_jsonb(t) - 'project_id')::text), '')) FROM outreach.send_request t",
    "SELECT md5(coalesce(string_agg((to_jsonb(t) - 'project_id')::text, '|' ORDER BY (to_jsonb(t) - 'project_id')::text), '')) FROM graph.entity t WHERE module = 'outreach'",
];

const NOT_IN_DEFAULT: [&str; 3] = [
    "SELECT count(*) FROM outreach.draft WHERE project_id IS DISTINCT FROM $1",
    "SELECT count(*) FROM outreach.send_request WHERE project_id IS DISTINCT FROM $1",
    "SELECT count(*) FROM graph.entity WHERE module = 'outreach' AND project_id IS DISTINCT FROM $1",
];

async fn seed(fx: &Fx) {
    // pre-contract shape: the job still serves held tables and resumability.
    for table in ["draft", "send_request"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "ALTER TABLE outreach.{table} ALTER COLUMN project_id DROP NOT NULL"
        )))
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    for n in 0..3_i64 {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO outreach.draft (id, number, on_behalf_of_user_id, to_addrs, subject, \
             submit_key, request_fingerprint, created_at, updated_at) \
             VALUES ($1, $2, $3, '{a@x.example}', 'Hello', $4, 'f', now(), now())",
        )
        .bind(id)
        .bind(n + 1)
        .bind(user(1).as_uuid())
        .bind(format!("draft:1:k{n}"))
        .execute(fx.test.admin())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, chip_state, \
             visibility, acl_principals) VALUES ($1, 'MD', $2, 'outreach', 'draft', 'Hello', \
             'todo', 'restricted', '{}')",
        )
        .bind(id)
        .bind(n + 1)
        .execute(fx.test.admin())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO outreach.send_request (id, sender_user_id, idempotency_key, \
             request_fingerprint, to_addrs, subject, status, created_at, updated_at) \
             VALUES ($1, $2, $3, 'f', '{a@x.example}', 'Hello', 'sending', now(), now())",
        )
        .bind(Uuid::now_v7())
        .bind(user(1).as_uuid())
        .bind(format!("user:1:k{n}"))
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
}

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

#[tokio::test]
async fn the_backfill_is_batched_resumable_idempotent_and_changes_only_the_project() {
    let fx = Fx::new().await;
    seed(&fx).await;
    let backfill = OutreachProjectBackfill::new(fx.test.db().clone(), fx.graph.clone());
    let cx = wrapt_core::Ctx::system("outreach.tests", fx.clock.clone());
    let before = hashes(&fx).await;
    assert_eq!(backfill.count_rows(&cx).await.unwrap(), 6);
    assert_eq!(backfill.count_entities(&cx).await.unwrap(), 3);

    // Interrupted after one batch of two: not done, work remains.
    let calls = AtomicUsize::new(0);
    let first = backfill
        .backfill(&cx, 2, || calls.fetch_add(1, Ordering::SeqCst) >= 1)
        .await
        .unwrap();
    assert!(!first.done);
    assert_eq!(first.rows, 2);

    let second = backfill.backfill(&cx, 2, || false).await.unwrap();
    assert!(second.done);
    assert_eq!((second.rows, second.entities), (4, 3));
    for sql in NOT_IN_DEFAULT {
        let n: i64 = sqlx::query_scalar(sql)
            .bind(DEFAULT_PROJECT_ID)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
        assert_eq!(n, 0, "{sql}");
    }
    assert_eq!(backfill.count_rows(&cx).await.unwrap(), 0);
    assert_eq!(backfill.count_entities(&cx).await.unwrap(), 0);

    let third = backfill.backfill(&cx, 2, || false).await.unwrap();
    assert_eq!((third.rows, third.entities, third.done), (0, 0, true));
    assert_eq!(hashes(&fx).await, before);
}
