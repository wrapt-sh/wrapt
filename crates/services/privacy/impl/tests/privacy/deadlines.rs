//! The 30-day deadline (plan D8): day-20 alert and day-25 escalation, each once.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::{World, builder};
use wrapt_core::time::Timestamp;
use wrapt_jobs::JobDraft;
use wrapt_privacy::SCHEMA;
use wrapt_privacy_api::{Phase, RequestType};

fn days_ago(w: &World, days: i64) -> Timestamp {
    Timestamp::from_jiff(
        w.now()
            .as_jiff()
            .checked_sub(jiff::SignedDuration::from_hours(24 * days))
            .unwrap(),
    )
}

async fn open_at(w: &World, t: RequestType, received_days_ago: i64) -> uuid::Uuid {
    let mut intake = w.intake(t);
    intake.received_at = Some(days_ago(w, received_days_ago));
    w.privacy.intake(&w.admin(), intake).await.unwrap().id
}

#[tokio::test]
async fn the_day_twenty_alert_fires_once() {
    let (b, _) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    let id = open_at(&w, RequestType::Access, 19).await;
    let report = w.privacy.check_deadlines().await.unwrap();
    assert_eq!((report.due_soon, report.at_risk), (0, 0));

    w.advance_days(1); // day 20
    let report = w.privacy.check_deadlines().await.unwrap();
    assert_eq!((report.due_soon, report.at_risk), (1, 0));
    let events = w.events_of("privacy.request.due_soon").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["request_id"], id.to_string());
    assert_eq!(events[0]["days_open"], 20);
    assert_eq!(events[0]["status"], "received");
    assert!(!events[0].to_string().to_lowercase().contains("rowan"));
    assert!(
        w.privacy
            .get(&w.admin(), id)
            .await
            .unwrap()
            .request
            .alerted_at
            .is_some()
    );

    for _ in 0..3 {
        w.advance_days(1);
        let again = w.privacy.check_deadlines().await.unwrap();
        assert_eq!((again.due_soon, again.at_risk), (0, 0), "alerts fire once");
    }
    assert_eq!(w.events_of("privacy.request.due_soon").await.len(), 1);
}

#[tokio::test]
async fn the_day_twenty_five_escalation_needs_a_failed_task_and_fires_once() {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    alpha.invalid_erase();
    // Day 24 when the handlers fail.
    let id = open_at(&w, RequestType::Erasure, 24).await;
    w.privacy.verify(&w.admin(), id).await.unwrap();
    w.drain().await;
    assert_eq!(w.status(id).await, "failed");
    let report = w.privacy.check_deadlines().await.unwrap();
    assert_eq!(
        (report.due_soon, report.at_risk),
        (1, 0),
        "day 24: the alert only"
    );

    w.advance_days(1); // day 25
    let report = w.privacy.check_deadlines().await.unwrap();
    assert_eq!((report.due_soon, report.at_risk), (0, 1));
    let events = w.events_of("privacy.request.at_risk").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["failed_tasks"], 1);
    assert_eq!(events[0]["days_open"], 25);
    assert!(
        w.privacy
            .get(&w.admin(), id)
            .await
            .unwrap()
            .request
            .escalated_at
            .is_some()
    );
    w.advance_days(2);
    let again = w.privacy.check_deadlines().await.unwrap();
    assert_eq!((again.due_soon, again.at_risk), (0, 0));
}

#[tokio::test]
async fn no_escalation_without_a_failed_task_and_none_for_finished_requests() {
    let (b, _) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    let stuck = open_at(&w, RequestType::Access, 26).await;
    let closed = w.verified(RequestType::Objection).await;
    w.privacy
        .close(&w.admin(), closed.id, "Done")
        .await
        .unwrap();
    sqlx::query("UPDATE privacy.request SET received_at = $2 WHERE id = $1")
        .bind(closed.id)
        .bind(days_ago(&w, 26))
        .execute(w.test.admin())
        .await
        .unwrap();
    let report = w.privacy.check_deadlines().await.unwrap();
    assert_eq!((report.due_soon, report.at_risk), (1, 0));
    let alerted: Vec<_> = w.events_of("privacy.request.due_soon").await;
    assert_eq!(alerted[0]["request_id"], stuck.to_string());
}

#[tokio::test]
async fn the_deadline_job_runs_from_the_queue_and_sets_the_gauges() {
    let (b, _) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    open_at(&w, RequestType::Access, 22).await;
    open_at(&w, RequestType::Access, 3).await;
    let mut tx = wrapt_db::Tx::begin(&w.db, SCHEMA, &w.system())
        .await
        .unwrap();
    w.jobs
        .enqueue(&mut tx, JobDraft::new("privacy.deadlines", &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    w.drain().await;
    assert_eq!(w.events_of("privacy.request.due_soon").await.len(), 1);
    let snapshot = w.privacy.metrics().snapshot();
    assert_eq!(snapshot.open_requests, 2);
    assert_eq!(snapshot.days_to_due_min, Some(8));
}

struct Admins(Vec<uuid::Uuid>);

#[async_trait::async_trait]
impl wrapt_privacy::AdminDirectory for Admins {
    async fn active_admins(&self, _cx: &wrapt_core::Ctx) -> Result<Vec<uuid::Uuid>, String> {
        Ok(self.0.clone())
    }
}

#[tokio::test]
async fn the_alerts_carry_the_active_admins_the_directory_names() {
    let (b, _) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    w.privacy
        .bind_admins(std::sync::Arc::new(Admins(vec![support::ADMIN.as_uuid()])));
    open_at(&w, RequestType::Access, 20).await;
    w.privacy.check_deadlines().await.unwrap();
    let events = w.events_of("privacy.request.due_soon").await;
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0]["recipients"],
        json!([support::ADMIN.as_uuid().to_string()])
    );
}
