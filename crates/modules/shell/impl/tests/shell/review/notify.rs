//! D12: kind-only proposal notices are acknowledged before the consumer advances.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::json;
use support::{review::*, user};
use wrapt_core::id::UserId;
use wrapt_db::Db;
use wrapt_realtime::broadcast::BroadcastMessage;
use wrapt_shell::{PublishFailed, Publisher};

#[derive(Default)]
struct Capture {
    sent: Mutex<Vec<BroadcastMessage>>,
    calls: AtomicUsize,
    fail: AtomicBool,
    block: AtomicBool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[async_trait]
impl Publisher for Capture {
    async fn publish(&self, _db: &Db, messages: &[BroadcastMessage]) -> Result<(), PublishFailed> {
        if !messages.iter().any(|m| matches!(m, BroadcastMessage::User { kind, .. } if kind.starts_with("review.proposal."))) {
            return Ok(());
        }
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail.swap(false, Ordering::SeqCst) {
            return Err(PublishFailed("fixture publisher unavailable".into()));
        }
        if self.block.load(Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.notified().await;
        }
        self.sent.lock().unwrap().extend_from_slice(messages);
        Ok(())
    }
}

fn recipients(capture: &Capture, event_type: &str) -> Vec<UserId> {
    let mut users = capture
        .sent
        .lock()
        .unwrap()
        .iter()
        .filter_map(|message| match message {
            BroadcastMessage::User {
                user_id,
                kind,
                reference,
                id,
                acl,
                entity_id,
            } if kind == event_type => {
                assert!(
                    reference.is_none() && id.is_none() && acl.is_none() && entity_id.is_none(),
                    "a proposal notice carries only its kind"
                );
                Some(*user_id)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    users.sort();
    users
}

#[tokio::test]
async fn user_me_notices_reach_each_reviewer_and_created_by_for_submit_and_decision() {
    let capture = Arc::new(Capture::default());
    let fx = ReviewFx::publishing(capture.clone()).await;
    let target = fx.target(json!({"name":"A"})).await;
    let mut d = draft(Some(&target), "notices", "name", json!("B"));
    d.reviewers = vec![user(2), user(3)];
    let proposal = fx.service().submit(&fx.ctx(1), d).await.unwrap().proposal;
    let reply = fx
        .api()
        .decide_proposal(
            "u2",
            &proposal.key.to_string(),
            "reject",
            json!({"reason_code":"wrong"}),
            Some(1),
        )
        .await;
    assert_eq!(reply.status, 200, "{:?}", reply.body);
    let report = fx.drain().await;
    for kind in ["review.proposal.submitted", "review.proposal.rejected"] {
        assert_eq!(recipients(&capture, kind), [user(1), user(2), user(3)]);
    }
    assert_eq!(capture.calls.load(Ordering::SeqCst), 2);
    assert_eq!(report.parked["shell.notify"], 0);
    fx.drain().await;
    assert_eq!(
        capture.sent.lock().unwrap().len(),
        6,
        "the cursor already advanced"
    );
    fx.replay("shell.notify").await;
    assert_eq!(
        capture.sent.lock().unwrap().len(),
        12,
        "notices are at least once"
    );
}

#[tokio::test]
async fn proposal_recipients_are_deduplicated_including_the_creator() {
    let capture = Arc::new(Capture::default());
    let fx = ReviewFx::publishing(capture.clone()).await;
    let target = fx.target(json!({"name":"A"})).await;
    let mut d = draft(Some(&target), "dedupe", "name", json!("B"));
    d.reviewers = vec![user(1), user(2)];
    fx.service().submit(&fx.ctx(1), d).await.unwrap();
    // Exercise payload duplicates even if the submitting service normalizes its reviewers.
    sqlx::query("UPDATE events.outbox SET payload = jsonb_set(payload, '{reviewers}', $1) WHERE type = 'review.proposal.submitted'")
        .bind(json!([user(2), user(1), user(2), user(1)])).execute(fx.test.admin()).await.unwrap();
    fx.drain().await;
    assert_eq!(
        recipients(&capture, "review.proposal.submitted"),
        [user(1), user(2)]
    );
}

#[tokio::test]
async fn test_facet_suppresses_all_proposal_notices() {
    let capture = Arc::new(Capture::default());
    let fx = ReviewFx::publishing(capture.clone()).await;
    let target = fx.target(json!({"name":"A"})).await;
    let proposal = fx
        .service()
        .submit(
            &fx.ctx(1),
            draft(Some(&target), "test-notices", "name", json!("B")),
        )
        .await
        .unwrap()
        .proposal;
    let reply = fx
        .api()
        .decide_proposal(
            "u1",
            &proposal.key.to_string(),
            "reject",
            json!({"reason_code":"wrong"}),
            Some(1),
        )
        .await;
    assert_eq!(reply.status, 200);
    sqlx::query("UPDATE events.outbox SET facets = facets || '{\"test\":true}'::jsonb WHERE type LIKE 'review.proposal.%'")
        .execute(fx.test.admin()).await.unwrap();
    fx.drain().await;
    assert!(capture.sent.lock().unwrap().is_empty());
    assert_eq!(capture.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn proposal_publish_failure_retries_and_waits_for_acknowledgement() {
    let capture = Arc::new(Capture::default());
    capture.fail.store(true, Ordering::SeqCst);
    capture.block.store(true, Ordering::SeqCst);
    let fx = ReviewFx::publishing(capture.clone()).await;
    let target = fx.target(json!({"name":"A"})).await;
    fx.service()
        .submit(&fx.ctx(1), draft(Some(&target), "ack", "name", json!("B")))
        .await
        .unwrap();
    let mut drain = Box::pin(fx.drain());
    tokio::select! {
        () = capture.entered.notified() => {},
        result = &mut drain => panic!("the consumer returned without publishing: {result:?}"),
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut drain)
            .await
            .is_err()
    );
    assert!(capture.sent.lock().unwrap().is_empty());
    capture.release.notify_one();
    let report = drain.await;
    assert_eq!(
        capture.calls.load(Ordering::SeqCst),
        2,
        "one failed attempt and one acknowledged attempt"
    );
    assert_eq!(recipients(&capture, "review.proposal.submitted"), [user(1)]);
    assert_eq!(report.parked["shell.notify"], 0);
}
