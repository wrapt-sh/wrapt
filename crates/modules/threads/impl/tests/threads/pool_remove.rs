//! Removing a seat bucket (plan threads-ux-v2 D16.4, THR-FR-125): the guards, the audit row, the
//! event, the Inbox alert, and one test per query path proving a removed bucket is invisible.

use serde_json::json;
use wrapt_threads::pool::{confirm_released, report_limit};
use wrapt_threads_api::internal::{LimitReport, LimitSignal};
use wrapt_threads_api::{
    BucketAction, BucketId, BucketSharing, QueueReason, SetCredential, ThreadAgent, ThreadStatus,
    ThreadsError, UpdateBucket,
};

use crate::support::*;

async fn start_as(fx: &Fx, n: u128, goal: &str) -> wrapt_threads_api::Thread {
    fx.service
        .create(&fx.cx(member(n)), start_input(goal))
        .await
        .unwrap()
}

async fn remove(fx: &Fx, id: BucketId) -> Result<(), ThreadsError> {
    fx.pool_service()
        .remove_bucket(&fx.admin_cx(), id, None)
        .await
}

#[tokio::test]
async fn removing_sets_removed_at_and_answers_not_found_the_second_time() {
    let fx = Fx::with_pool().await;
    let b = fx
        .seat(
            "claude-pool-01",
            BucketSharing::Pooled,
            None,
            2,
            pooling::TOKEN_A,
        )
        .await;
    remove(&fx, b.id).await.unwrap();
    let at: Option<wrapt_core::Timestamp> =
        sqlx::query_scalar("SELECT removed_at FROM threads.capacity_bucket WHERE id = $1")
            .bind(b.id.as_uuid())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(at.is_some());
    assert_eq!(remove(&fx, b.id).await, Err(ThreadsError::NotFound));
    assert_eq!(
        remove(&fx, BucketId::from_uuid(uuid::Uuid::now_v7())).await,
        Err(ThreadsError::NotFound)
    );
}

#[tokio::test]
async fn only_a_fresh_administrator_may_remove_and_a_stale_version_is_refused() {
    let fx = Fx::with_pool().await;
    let b = fx
        .seat(
            "claude-pool-01",
            BucketSharing::Pooled,
            None,
            2,
            pooling::TOKEN_A,
        )
        .await;
    let svc = fx.pool_service();
    for who in [member(1), guest(3)] {
        assert_eq!(
            svc.remove_bucket(&fx.cx(who), b.id, None).await,
            Err(ThreadsError::Forbidden)
        );
    }
    assert_eq!(
        svc.remove_bucket(&fx.stale_admin_cx(), b.id, None).await,
        Err(ThreadsError::StepUpRequired)
    );
    let stale = b.version.next().unwrap();
    assert!(matches!(
        svc.remove_bucket(&fx.admin_cx(), b.id, Some(stale)).await,
        Err(ThreadsError::VersionConflict { .. })
    ));
    // Nothing was removed by the refusals.
    assert_eq!(svc.buckets(&fx.admin_cx()).await.unwrap().len(), 1);
    svc.remove_bucket(&fx.admin_cx(), b.id, Some(b.version))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_bucket_with_a_live_lease_is_in_use_until_the_release_is_confirmed() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    let b = fx
        .seat(
            "claude-pool-01",
            BucketSharing::Pooled,
            None,
            1,
            pooling::TOKEN_A,
        )
        .await;
    let t = start_as(&fx, 1, "holds").await;
    assert_eq!(remove(&fx, b.id).await, Err(ThreadsError::BucketInUse));
    // A releasing lease still holds the slot.
    fx.service
        .suspend(&fx.cx(member(1)), &t.summary.key, None)
        .await
        .unwrap();
    assert_eq!(fx.lease_count("releasing").await, 1);
    assert_eq!(remove(&fx, b.id).await, Err(ThreadsError::BucketInUse));
    confirm_released(&fx.deps, &t.summary.key).await.unwrap();
    remove(&fx, b.id).await.unwrap();
    // The lease row and its history stay.
    assert_eq!(fx.lease_count("released").await, 1);
    // The refused attempts wrote no event.
    assert_eq!(fx.events("threads.bucket.removed").await.len(), 1);
}

#[tokio::test]
async fn removal_writes_an_audit_row_the_event_and_resolves_the_unhealthy_alert() {
    let fx = Fx::with_pool().await;
    let b = fx
        .seat(
            "claude-pool-01",
            BucketSharing::Pooled,
            None,
            2,
            pooling::TOKEN_A,
        )
        .await;
    remove(&fx, b.id).await.unwrap();
    // The audit row names the bucket and the action, nothing secret.
    let (category, details): (String, serde_json::Value) = sqlx::query_as(
        "SELECT category, details FROM audit.entry WHERE action = 'threads.bucket_removed'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(category, "security");
    assert_eq!(details, json!({"bucket": "claude-pool-01"}));
    // The event, organisation-visible like its sibling.
    assert_eq!(fx.events("threads.bucket.removed").await.len(), 1);
    let payload: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM events.outbox WHERE type = 'threads.bucket.removed'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        payload,
        json!({
            "bucket_id": b.id.as_uuid(),
            "label": "claude-pool-01",
            "agent": "claude",
            "by": user(4).as_uuid(),
        })
    );
    let (acl, subject): (String, String) = sqlx::query_as(
        "SELECT acl->>'visibility', subject_ref FROM events.outbox WHERE type = 'threads.bucket.removed'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(acl, "org");
    assert_eq!(subject, format!("thread_bucket:{}", b.id.as_uuid()));
    assert!(!payload.to_string().contains("fictional-secret"));
    // The open "seat is unhealthy" Inbox item of this bucket is resolved.
    assert_eq!(
        fx.inbox.calls(),
        vec![(
            "threads.bucket_unhealthy".to_owned(),
            format!("bucket_unhealthy:{}", b.id.as_uuid())
        )]
    );
}

#[tokio::test]
async fn a_removed_bucket_cannot_be_changed_checked_or_given_a_credential() {
    let fx = Fx::with_pool().await;
    let b = fx
        .seat(
            "claude-pool-01",
            BucketSharing::Pooled,
            None,
            2,
            pooling::TOKEN_A,
        )
        .await;
    remove(&fx, b.id).await.unwrap();
    let svc = fx.pool_service();
    let cx = fx.admin_cx();
    let patch = UpdateBucket {
        label: None,
        plan: None,
        slots: Some(3),
        account_email: None,
    };
    assert_eq!(
        svc.update_bucket(&cx, b.id, patch, None).await.unwrap_err(),
        ThreadsError::NotFound
    );
    assert_eq!(
        svc.bucket_action(&cx, b.id, BucketAction::Enable)
            .await
            .unwrap_err(),
        ThreadsError::NotFound
    );
    assert_eq!(
        svc.check_bucket(&cx, b.id).await.unwrap_err(),
        ThreadsError::NotFound
    );
    assert_eq!(
        svc.set_credential(
            &cx,
            b.id,
            SetCredential {
                credential_type: wrapt_threads_api::CredentialType::ClaudeOauthToken,
                secret: pooling::TOKEN_B.to_owned(),
            }
        )
        .await
        .unwrap_err(),
        ThreadsError::NotFound
    );
}

// --- one test per query path ---------------------------------------------------------------

#[tokio::test]
async fn buckets_and_summary_skip_a_removed_bucket() {
    let fx = Fx::with_pool().await;
    let gone = fx
        .seat("a-pool", BucketSharing::Pooled, None, 2, pooling::TOKEN_A)
        .await;
    fx.seat("b-pool", BucketSharing::Pooled, None, 1, pooling::TOKEN_B)
        .await;
    remove(&fx, gone.id).await.unwrap();
    let svc = fx.pool_service();
    let labels: Vec<String> = svc
        .buckets(&fx.admin_cx())
        .await
        .unwrap()
        .into_iter()
        .map(|b| b.label)
        .collect();
    assert_eq!(labels, ["b-pool"]);
    let s = svc.summary(&fx.admin_cx()).await.unwrap();
    assert_eq!((s.total, s.free), (1, 1));
}

#[tokio::test]
async fn a_removed_bucket_is_never_leased_or_previewed() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    let only = fx
        .seat("a-pool", BucketSharing::Pooled, None, 2, pooling::TOKEN_A)
        .await;
    remove(&fx, only.id).await.unwrap();
    let o = fx.service.options(&fx.cx(member(1))).await.unwrap();
    let claude = &o.capacity[&ThreadAgent::Claude];
    assert!(claude.would_queue);
    // A removed bucket is no account: a Claude Code thread is refused (OS5b-1 D5).
    let e = fx
        .service
        .create(&fx.cx(member(1)), start_input("no seat"))
        .await
        .unwrap_err();
    assert!(matches!(e, ThreadsError::Invalid(_)), "{e:?}");
    assert_eq!(fx.lease_count("active").await, 0);
    // Another bucket serves instead; the removed one sorts first by label and is still out.
    fx.seat("b-pool", BucketSharing::Pooled, None, 2, pooling::TOKEN_B)
        .await;
    let t = start_as(&fx, 1, "a seat").await;
    assert_ne!(t.summary.status, ThreadStatus::Queued);
    let label: String = sqlx::query_scalar(
        "SELECT b.label FROM threads.pool_lease l JOIN threads.capacity_bucket b ON b.id = l.bucket_id",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(label, "b-pool");
}

#[tokio::test]
async fn a_removed_bucket_gives_no_queue_reason_of_its_own() {
    let fx = Fx::with_pool().await;
    // Without an acceptance an unaccepted pooled bucket says so; removed, it says nothing special.
    let b = fx
        .seat("a-pool", BucketSharing::Pooled, None, 2, pooling::TOKEN_A)
        .await;
    let before = start_as(&fx, 1, "before").await;
    assert_eq!(
        before.queue_reason,
        Some(QueueReason::PooledAcceptanceRequired)
    );
    remove(&fx, b.id).await.unwrap();
    let got = fx
        .service
        .get(&fx.cx(member(1)), &before.summary.key)
        .await
        .unwrap();
    assert_eq!(got.queue_reason, Some(QueueReason::NoFreeSeat));
    // A new thread cannot start at all now: the options say why, with no queue reason
    // (OS5b-1 D3).
    let o = fx.service.options(&fx.cx(member(1))).await.unwrap();
    assert_eq!(o.capacity[&ThreadAgent::Claude].reason, None);
    let claude = o
        .agents
        .iter()
        .find(|a| a.agent == ThreadAgent::Claude)
        .unwrap();
    assert_eq!(
        claude.unavailable.as_ref().map(|u| u.code),
        Some(wrapt_threads_api::AgentUnavailableCode::NotConnected)
    );
}

#[tokio::test]
async fn eligibility_seat_existence_and_the_queue_estimate_skip_a_removed_bucket() {
    let fx = Fx::with_pool().await;
    let b = fx
        .seat(
            "ann-seat",
            BucketSharing::Personal,
            Some(1),
            1,
            pooling::TOKEN_A,
        )
        .await;
    let cooling_until = plus(fx.now(), 600);
    sqlx::query(
        "UPDATE threads.capacity_bucket SET status = 'cooling', cooling_until = $2 WHERE id = $1",
    )
    .bind(b.id.as_uuid())
    .bind(cooling_until)
    .execute(fx.test.admin())
    .await
    .unwrap();
    let leases = fx.deps.leases.clone();
    let mut tx = fx.tx().await;
    assert!(
        leases
            .seat_exists(
                &mut tx,
                user(1),
                wrapt_threads_api::BucketProvider::Anthropic
            )
            .await
            .unwrap()
    );
    assert_eq!(
        leases
            .queue_estimate(&mut tx, wrapt_threads_api::BucketProvider::Anthropic)
            .await
            .unwrap(),
        Some(cooling_until)
    );
    tx.rollback().await.unwrap();
    remove(&fx, b.id).await.unwrap();
    fx.advance(1200);
    let mut tx = fx.tx().await;
    assert!(
        !leases
            .eligible(
                &mut tx,
                user(1),
                wrapt_threads_api::BucketProvider::Anthropic
            )
            .await
            .unwrap()
    );
    assert!(
        !leases
            .seat_exists(
                &mut tx,
                user(1),
                wrapt_threads_api::BucketProvider::Anthropic
            )
            .await
            .unwrap()
    );
    assert_eq!(
        leases
            .queue_estimate(&mut tx, wrapt_threads_api::BucketProvider::Anthropic)
            .await
            .unwrap(),
        None
    );
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn the_probe_and_the_uncool_job_skip_a_removed_bucket() {
    let fx = Fx::with_pool().await;
    let b = fx
        .seat("a-pool", BucketSharing::Pooled, None, 2, pooling::TOKEN_A)
        .await;
    remove(&fx, b.id).await.unwrap();
    assert_eq!(
        wrapt_threads::pool::health::check_all(&fx.deps)
            .await
            .unwrap(),
        0
    );
    assert_eq!(fx.probe.calls.lock().unwrap().len(), 0);
    sqlx::query(
        "UPDATE threads.capacity_bucket SET status = 'cooling', cooling_until = $2 WHERE id = $1",
    )
    .bind(b.id.as_uuid())
    .bind(plus(fx.now(), -10))
    .execute(fx.test.admin())
    .await
    .unwrap();
    wrapt_threads::pool::jobs::uncool(&fx.deps).await.unwrap();
    assert_eq!(fx.bucket_status(b.id).await, "cooling", "left alone");
}

#[tokio::test]
async fn a_limit_hit_rotation_never_picks_a_removed_bucket() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat("a-pool", BucketSharing::Pooled, None, 1, pooling::TOKEN_A)
        .await;
    let spare = fx
        .seat("b-pool", BucketSharing::Pooled, None, 1, pooling::TOKEN_B)
        .await;
    remove(&fx, spare.id).await.unwrap();
    let t = start_as(&fx, 1, "work").await;
    assert_eq!(t.summary.status, ThreadStatus::Provisioning);
    report_limit(
        &fx.deps,
        &t.summary.key,
        &LimitReport {
            generation: 1,
            lease_fence: 1,
            signal: LimitSignal::LimitHit,
            resets_at: None,
            five_hour_pct: None,
            weekly_pct: None,
        },
    )
    .await
    .unwrap();
    // The removed spare is not chosen as the rotation target.
    let leased: i64 =
        sqlx::query_scalar("SELECT count(*) FROM threads.pool_lease WHERE bucket_id = $1")
            .bind(spare.id.as_uuid())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(leased, 0);
}

#[tokio::test]
async fn a_removed_bucket_frees_its_label_but_two_live_buckets_cannot_share_one() {
    let fx = Fx::with_pool().await;
    let first = fx
        .seat(
            "claude-pool-01",
            BucketSharing::Pooled,
            None,
            2,
            pooling::TOKEN_A,
        )
        .await;
    let create = |label: &str| wrapt_threads_api::CreateBucket {
        label: Some(label.to_owned()),
        provider: wrapt_threads_api::BucketProvider::Anthropic,
        plan: None,
        sharing: BucketSharing::Pooled,
        holder_id: None,
        slots: Some(2),
        account_email: None,
        credential: None,
    };
    let svc = fx.pool_service();
    assert!(matches!(
        svc.create_bucket(&fx.admin_cx(), create("claude-pool-01"))
            .await,
        Err(ThreadsError::Conflict(_))
    ));
    remove(&fx, first.id).await.unwrap();
    let again = svc
        .create_bucket(&fx.admin_cx(), create("claude-pool-01"))
        .await
        .unwrap();
    assert_ne!(again.id, first.id);
    assert!(matches!(
        svc.create_bucket(&fx.admin_cx(), create("claude-pool-01"))
            .await,
        Err(ThreadsError::Conflict(_))
    ));
}
