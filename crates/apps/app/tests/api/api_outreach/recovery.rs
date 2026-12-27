//! A claim that never settled: replay and the sweeper recover it from the receipt or declare it
//! `unknown_outcome`, and never retry it.

use jiff::SignedDuration;
use serde_json::json;
use wrapt_jobs::JobDraft;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

use crate::api_outreach::client::{body, key, world};
use crate::api_outreach::send::insert_sending;
use crate::support::TOM;

#[tokio::test]
async fn a_stale_claim_without_a_receipt_is_unknown_outcome_on_replay() {
    let w = world().await;
    let k = key();
    insert_sending(&w, TOM, &k, &body()).await;
    w.api.t.clock.advance(SignedDuration::from_secs(180));
    let r = w.send(&w.api.tom, &k, &body()).await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert_eq!(r.body["status"], "failed");
    assert_eq!(r.body["error_code"], "unknown_outcome");
    assert!(w.fake.sent_messages().is_empty(), "never retried");
    assert_eq!(w.audit("outreach.message.failed").await.len(), 1);
}

async fn sweep(w: &crate::api_outreach::client::World) {
    let t = &w.api.t;
    let cx = wrapt_core::Ctx::system("outreach.tests", t.app.platform.clock.clone());
    let mut tx = wrapt_db::Tx::begin(&t.app.platform.db, wrapt_outreach::SCHEMA, &cx)
        .await
        .unwrap();
    t.app
        .platform
        .late_jobs
        .get()
        .unwrap()
        .enqueue(&mut tx, JobDraft::new(wrapt_outreach::SWEEP, &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    drain_until_idle(&t.app.jobs, t.test.db(), DrainOptions::new())
        .await
        .unwrap();
}

#[tokio::test]
async fn the_sweeper_settles_a_stale_claim_without_a_receipt_as_unknown_outcome() {
    let w = world().await;
    let k = key();
    insert_sending(&w, TOM, &k, &body()).await;
    // Under two minutes: untouched.
    sweep(&w).await;
    let status: String = sqlx::query_scalar("SELECT status FROM outreach.send_request")
        .fetch_one(w.api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "sending");
    w.api.t.clock.advance(SignedDuration::from_secs(180));
    sweep(&w).await;
    let (status, code): (String, Option<String>) =
        sqlx::query_as("SELECT status, error_code FROM outreach.send_request")
            .fetch_one(w.api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(
        (status.as_str(), code.as_deref()),
        ("failed", Some("unknown_outcome"))
    );
    assert!(w.fake.sent_messages().is_empty());
}

#[tokio::test]
async fn a_committed_receipt_recovers_a_claim_as_sent_without_a_second_call() {
    let w = world().await;
    let k = key();
    let first = w.send(&w.api.tom, &k, &body()).await;
    assert_eq!(first.status, 201, "{}", first.show());
    // The server died after the receipt committed but before the claim was settled.
    sqlx::query(
        "UPDATE outreach.send_request SET status = 'sending', sent_at = NULL, receipt_id = NULL, \
         provider_message_id = NULL, provider_thread_id = NULL",
    )
    .execute(w.api.t.test.admin())
    .await
    .unwrap();
    w.api.t.clock.advance(SignedDuration::from_secs(180));
    sweep(&w).await;
    let (status, message, receipt): (String, Option<String>, Option<String>) =
        sqlx::query_as("SELECT status, provider_message_id, receipt_id FROM outreach.send_request")
            .fetch_one(w.api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(status, "sent");
    assert_eq!(
        message.as_deref(),
        Some(w.fake.sent_messages()[0].id.as_str())
    );
    assert!(receipt.is_some());
    assert_eq!(w.fake.sent_messages().len(), 1);
}
