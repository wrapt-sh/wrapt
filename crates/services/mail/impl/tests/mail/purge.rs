//! G3.14: retention, stale-message recovery and the maintenance schedule.
#![allow(clippy::unwrap_used)]
use crate::g3;

use g3::*;
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;
use wrapt_mail::{purge_schedule, testing::ScriptedTransport};
use wrapt_mail_api::{EmailSender, codes};
use wrapt_testkit::jobs::jobs_of_kind;

#[tokio::test]
async fn retention_deletes_old_finals_keeps_young_rows_and_allows_key_reuse() {
    let e = env(Arc::new(ScriptedTransport::new(vec![accepted()]))).await;
    let old = e.mail.send(&e.cx, message("purged.key")).await.unwrap().id;
    let young = e.mail.send(&e.cx, message("young")).await.unwrap().id;
    let cutoff = plus(now(&e), -90 * 86400);
    age(&e.test, old, plus(cutoff, -1)).await;
    // The cutoff is strict: records exactly on it remain.
    age(&e.test, young, cutoff).await;
    let report = e.mail.core().sweep(&e.cx, cutoff).await.unwrap();
    assert_eq!((report.deleted, report.abandoned), (1, 0));
    assert_eq!(count(&e.test).await, 1);
    let recreated = e.mail.enqueue(&e.cx, message("purged.key")).await.unwrap();
    assert!(recreated.created);
    assert_ne!(recreated.id, old);
    assert_eq!(row(&e.test, young).await.status, "sent");
}

#[tokio::test]
async fn sweep_abandons_idle_pending_and_sending_rows_but_keeps_active_rows() {
    let e = env(Arc::new(ScriptedTransport::new(vec![transient()]))).await;
    let idle = e.mail.enqueue(&e.cx, message("idle")).await.unwrap().id;
    let sending = e.mail.enqueue(&e.cx, message("sending")).await.unwrap().id;
    let active = e.mail.enqueue(&e.cx, message("active")).await.unwrap().id;
    let boundary = e.mail.enqueue(&e.cx, message("boundary")).await.unwrap().id;
    let stale = plus(now(&e), -86400 - 1);
    age(&e.test, idle, stale).await;
    age(&e.test, sending, stale).await;
    age(&e.test, boundary, plus(now(&e), -86400)).await;
    sqlx::query(
        "UPDATE mail.message SET status = 'sending', lease_until = $2, attempts = 1 WHERE id = $1",
    )
    .bind(sending.as_uuid())
    .bind(plus(now(&e), -1))
    .execute(e.test.admin())
    .await
    .unwrap();
    let report = e
        .mail
        .core()
        .sweep(&e.cx, plus(now(&e), -90 * 86400))
        .await
        .unwrap();
    assert_eq!((report.deleted, report.abandoned), (0, 2));
    for id in [idle, sending] {
        let row = row(&e.test, id).await;
        assert_eq!(
            (row.status.as_str(), row.error.as_deref()),
            ("failed", Some(codes::ABANDONED))
        );
        assert_cleared(&row);
    }
    for id in [active, boundary] {
        assert_eq!(row(&e.test, id).await.status, "pending");
    }
}

#[tokio::test]
async fn maintenance_job_deletes_2500_rows_in_batches_and_uses_the_static_schedule() {
    let e = env(Arc::new(ScriptedTransport::new(vec![]))).await;
    let ids: Vec<Uuid> = (0..2500).map(|_| Uuid::now_v7()).collect();
    let old = plus(now(&e), -91 * 86400);
    sqlx::query("INSERT INTO mail.message (id, idempotency_key, fingerprint, delivery, template, recipient, status, requested_by_kind, requested_by_user_id, correlation_id, created_at, updated_at, sent_at, finished_at) SELECT id, id::text, $2, 'queued', 'mail.test', 'maya@wrapt.example', 'sent', 'system', $3, id, $4, $4, $4, $4 FROM unnest($1::uuid[]) AS id")
        .bind(&ids).bind(vec![0_u8; 32]).bind(wrapt_core::principal::SYSTEM_USER_ID.as_uuid()).bind(old).execute(e.test.admin()).await.unwrap();
    let schedule = purge_schedule();
    assert_eq!(
        (
            schedule.name,
            schedule.kind,
            schedule.cron,
            schedule.timezone
        ),
        ("mail.purge", "mail.purge", "41 3 * * *", "UTC")
    );
    assert_eq!(schedule.misfire, wrapt_jobs::Misfire::RunOnce);
    assert_eq!(schedule.overlap, wrapt_jobs::Overlap::Skip);
    assert_eq!(schedule.args, json!({}));
    draft(&e, schedule.kind, schedule.args).await;
    assert_eq!(drain(&e).await.completed, 1);
    assert_eq!(count(&e.test).await, 0);
    let jobs = jobs_of_kind(&e.jobs, &e.db, "mail.purge").await.unwrap();
    assert_eq!(jobs[0].queue, "maintenance");
}
