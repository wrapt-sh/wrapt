//! `ThreadSummary.bucket_label`: the label of the bucket of the active lease, for administrators
//! only (UI6 A1, plan threads-ux-v2 D8: members never see which seat a thread holds).

use wrapt_threads_api::{BucketSharing, ListThreads, ThreadGroup, ThreadSummary};

use crate::support::*;

async fn start_as(fx: &Fx, n: u128, goal: &str) -> wrapt_threads_api::Thread {
    fx.service
        .create(&fx.cx(member(n)), start_input(goal))
        .await
        .unwrap()
}

async fn listed(fx: &Fx, group: ThreadGroup) -> Vec<ThreadSummary> {
    fx.service
        .list(
            &fx.cx(member(1)),
            ListThreads {
                group: Some(group),
                limit: Some(100),
                ..ListThreads::default()
            },
        )
        .await
        .unwrap()
        .items
}

#[tokio::test]
async fn the_summary_names_the_bucket_of_the_active_lease_to_administrators_only() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat(
        "claude-pool-01",
        BucketSharing::Pooled,
        None,
        1,
        pooling::TOKEN_A,
    )
    .await;
    let holder = start_as(&fx, 1, "holder").await;
    let queued = start_as(&fx, 2, "queued").await;
    // A member (the owner included) never sees the seat.
    assert_eq!(holder.summary.bucket_label, None);
    assert_eq!(queued.summary.bucket_label, None);

    let open = listed(&fx, ThreadGroup::Open).await;
    let find = |key: &str| open.iter().find(|t| t.key == key).unwrap().clone();
    assert_eq!(find(&holder.summary.key).bucket_label, None);
    let got = fx
        .service
        .get(&fx.cx(member(1)), &holder.summary.key)
        .await
        .unwrap();
    assert_eq!(got.summary.bucket_label, None);
    let wire = serde_json::to_value(&got.summary).unwrap();
    assert!(wire["bucket_label"].is_null());

    // An administrator sees it on the list and on the detail; a queued thread has none.
    let admin_list = fx
        .service
        .list(
            &fx.admin_cx(),
            ListThreads {
                group: Some(ThreadGroup::Open),
                limit: Some(100),
                ..ListThreads::default()
            },
        )
        .await
        .unwrap()
        .items;
    let admin_find = |key: &str| admin_list.iter().find(|t| t.key == key).unwrap().clone();
    assert_eq!(
        admin_find(&holder.summary.key).bucket_label.as_deref(),
        Some("claude-pool-01")
    );
    assert_eq!(admin_find(&queued.summary.key).bucket_label, None);
    let got = fx
        .service
        .get(&fx.admin_cx(), &holder.summary.key)
        .await
        .unwrap();
    assert_eq!(got.summary.bucket_label.as_deref(), Some("claude-pool-01"));

    // Once finished the lease is released: no label for anyone.
    fx.service
        .finish(
            &fx.cx(member(1)),
            &holder.summary.key,
            serde_json::from_value(serde_json::json!({"force": true})).unwrap(),
            None,
        )
        .await
        .unwrap();
    let got = fx
        .service
        .get(&fx.admin_cx(), &holder.summary.key)
        .await
        .unwrap();
    assert_eq!(got.summary.bucket_label, None);
}
