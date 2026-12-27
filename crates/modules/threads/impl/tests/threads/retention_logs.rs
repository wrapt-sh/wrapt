//! Retention of the Threads bookkeeping tables (retention plan D1, D2): released pool leases
//! after 180 days, non-feed `processed_event` markers after 180 days, and the sealed ciphertext
//! of a removed or revoked seat blanked 30 days after.

use sqlx::Row;
use uuid::Uuid;
use wrapt_config::RetentionConfig;
use wrapt_core::KeyProbe;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_threads::retention_logs::{Report, purge_logs};
use wrapt_threads::seats::probe_pool_credential;
use wrapt_threads_api::{BucketId, BucketSharing};

use crate::support::*;

const DAY: i64 = 86_400;

fn ago(fx: &Fx, days: i64) -> Timestamp {
    Timestamp::from_microsecond(fx.clock.now().as_microsecond() - days * DAY * 1_000_000).unwrap()
}

async fn run(fx: &Fx, cfg: &RetentionConfig) -> Report {
    purge_logs(fx.test.db(), &fx.system_cx(), cfg)
        .await
        .unwrap()
}

async fn seat(fx: &Fx, label: &str) -> (BucketId, Uuid) {
    let b = fx
        .seat(label, BucketSharing::Pooled, None, 2, pooling::TOKEN_A)
        .await;
    let credential =
        sqlx::query_scalar("SELECT id FROM threads.pool_credential WHERE bucket_id = $1")
            .bind(b.id.as_uuid())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    (b.id, credential)
}

/// Removes the bucket as an administrator with the clock `days` in the past.
async fn remove_ago(fx: &Fx, bucket: BucketId, days: i64) {
    let now = fx.clock.now();
    fx.clock.set(ago(fx, days));
    fx.pool_service()
        .remove_bucket(&fx.admin_cx(), bucket, None)
        .await
        .unwrap();
    fx.clock.set(now);
}

async fn lease(
    fx: &Fx,
    bucket: BucketId,
    credential: Uuid,
    thread: Option<Uuid>,
    state: &str,
    released_days_ago: Option<i64>,
) -> Uuid {
    let id = Uuid::now_v7();
    let fence: i64 =
        sqlx::query_scalar("SELECT coalesce(max(fence), 0) + 1 FROM threads.pool_lease")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    sqlx::query(
        "INSERT INTO threads.pool_lease (id, state, fence, holder_kind, holder_ref, thread_id, \
           bucket_id, credential_id, acquired_at, release_requested_at, released_at) \
         VALUES ($1, $2, $3, $7, $8, $4, $5, $6, $9, $10, $10)",
    )
    .bind(id)
    .bind(state)
    .bind(fence)
    .bind(thread)
    .bind(bucket.as_uuid())
    .bind(credential)
    .bind(if thread.is_some() {
        "thread"
    } else {
        "loop_run"
    })
    .bind(format!("ref-{fence}"))
    .bind(ago(fx, 400))
    .bind(released_days_ago.map(|d| ago(fx, d)))
    .execute(fx.test.admin())
    .await
    .unwrap();
    id
}

async fn leases(fx: &Fx) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT id FROM threads.pool_lease ORDER BY fence")
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn released_leases_go_180_days_after_release_and_live_ones_stay() {
    let fx = Fx::with_pool().await;
    let (bucket, credential) = seat(&fx, "claude-pool-01").await;
    let thread = fx
        .service
        .create(&fx.cx(member(1)), start_input("Write the release notes"))
        .await
        .unwrap();
    let thread = thread.summary.id.as_uuid();
    let old = lease(&fx, bucket, credential, Some(thread), "released", Some(181)).await;
    let old_loop = lease(&fx, bucket, credential, None, "released", Some(900)).await;
    let young = lease(&fx, bucket, credential, None, "released", Some(179)).await;
    let releasing = lease(&fx, bucket, credential, None, "releasing", None).await;
    let active = lease(&fx, bucket, credential, None, "active", None).await;
    assert_eq!(leases(&fx).await.len(), 5);
    let report = run(&fx, &RetentionConfig::approved()).await;
    assert_eq!(report.pool_lease.deleted, 2, "{report:?}");
    assert_eq!(leases(&fx).await, [young, releasing, active]);
    assert!(!leases(&fx).await.contains(&old) && !leases(&fx).await.contains(&old_loop));
    // The thread and the seat are untouched.
    let threads: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.thread WHERE id = $1")
        .bind(thread)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(threads, 1);
}

async fn marker(fx: &Fx, consumer: &str, n: u128, days: i64) {
    sqlx::query("INSERT INTO threads.processed_event (consumer, event_id, processed_at) VALUES ($1, $2, $3)")
        .bind(consumer)
        .bind(Uuid::from_u128(n))
        .bind(ago(fx, days))
        .execute(fx.test.admin())
        .await
        .unwrap();
}

async fn markers(fx: &Fx) -> Vec<(String, i64)> {
    sqlx::query(
        "SELECT consumer, event_id::text, processed_at FROM threads.processed_event ORDER BY 1, 2",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| {
        let id: String = r.get(1);
        (
            r.get::<String, _>(0),
            i64::from_str_radix(id.rsplit('-').next().unwrap(), 16).unwrap(),
        )
    })
    .collect()
}

#[tokio::test]
async fn markers_go_180_days_after_they_were_written_and_feed_rows_are_left_to_the_events_purger() {
    let fx = Fx::with_pool().await;
    for (consumer, n, days) in [
        ("sandbox.state", 1, 181),
        ("threads.provisioned", 2, 400),
        ("threads.contain", 3, 200),
        ("threads.waiting", 4, 181),
        ("threads.ttl", 5, 181),
        // Younger than 180 days: stay.
        ("sandbox.state", 6, 179),
        ("threads.provisioned", 7, 10),
        // A feed consumer's receipt, however old: the events purger owns it (replay bound).
        ("threads.acl_grant_changed", 8, 400),
    ] {
        marker(&fx, consumer, n, days).await;
    }
    let report = run(&fx, &RetentionConfig::approved()).await;
    assert_eq!(report.processed_event.deleted, 5, "{report:?}");
    assert_eq!(
        markers(&fx).await,
        [
            ("sandbox.state".to_owned(), 6),
            ("threads.acl_grant_changed".to_owned(), 8),
            ("threads.provisioned".to_owned(), 7),
        ]
    );
}

async fn sealed(fx: &Fx, credential: Uuid) -> (usize, usize) {
    let row = sqlx::query(
        "SELECT octet_length(ciphertext), octet_length(nonce) FROM threads.pool_credential WHERE id = $1",
    )
    .bind(credential)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    (
        usize::try_from(row.get::<i32, _>(0)).unwrap(),
        usize::try_from(row.get::<i32, _>(1)).unwrap(),
    )
}

#[tokio::test]
async fn the_ciphertext_of_a_seat_removed_over_30_days_ago_is_blanked_once() {
    let fx = Fx::with_pool().await;
    let (old, old_credential) = seat(&fx, "claude-pool-old").await;
    let (recent, recent_credential) = seat(&fx, "claude-pool-recent").await;
    let (_, active_credential) = seat(&fx, "claude-pool-active").await;
    // A released lease of the removed seat keeps its foreign key to the blanked row.
    lease(&fx, old, old_credential, None, "released", Some(40)).await;
    remove_ago(&fx, old, 31).await;
    remove_ago(&fx, recent, 29).await;
    let report = run(&fx, &RetentionConfig::approved()).await;
    assert_eq!(report.pool_credential_blanked, 1, "{report:?}");
    assert_eq!(sealed(&fx, old_credential).await.0, 0);
    // The nonce is not secret and the row is kept (its lease history points at it).
    assert!(sealed(&fx, old_credential).await.1 > 0);
    assert!(sealed(&fx, recent_credential).await.0 > 0);
    assert!(sealed(&fx, active_credential).await.0 > 0);
    // A blanked row is not blanked twice.
    let again = run(&fx, &RetentionConfig::approved()).await;
    assert_eq!(again.pool_credential_blanked, 0, "{again:?}");
    // Thirty days pass: the recent one follows, the active seat never does.
    fx.clock.set(ago(&fx, -2));
    let later = run(&fx, &RetentionConfig::approved()).await;
    assert_eq!(later.pool_credential_blanked, 1, "{later:?}");
    assert_eq!(sealed(&fx, recent_credential).await.0, 0);
    assert!(sealed(&fx, active_credential).await.0 > 0);
}

#[tokio::test]
async fn a_credential_marked_revoked_is_blanked_30_days_later_on_a_live_seat() {
    let fx = Fx::with_pool().await;
    let (_, revoked) = seat(&fx, "claude-pool-revoked").await;
    let (_, live) = seat(&fx, "claude-pool-live").await;
    sqlx::query("UPDATE threads.pool_credential SET revoked_at = $2 WHERE id = $1")
        .bind(revoked)
        .bind(ago(&fx, 31))
        .execute(fx.test.admin())
        .await
        .unwrap();
    let report = run(&fx, &RetentionConfig::approved()).await;
    assert_eq!(report.pool_credential_blanked, 1, "{report:?}");
    assert_eq!(sealed(&fx, revoked).await.0, 0);
    assert!(sealed(&fx, live).await.0 > 0);
}

async fn probe(fx: &Fx) -> KeyProbe {
    let cx = fx.system_cx();
    probe_pool_credential(fx.test.db(), &cx, fx.deps.seats.as_ref())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_seat_key_probe_ignores_a_blanked_credential() {
    let fx = Fx::with_pool().await;
    let (gone, _) = seat(&fx, "claude-pool-gone").await;
    remove_ago(&fx, gone, 40).await;
    run(&fx, &RetentionConfig::approved()).await;
    // Only a blanked row is left: there is nothing sealed to open, which is not a failure.
    assert_eq!(probe(&fx).await, KeyProbe::Empty);
    seat(&fx, "claude-pool-live").await;
    assert_eq!(probe(&fx).await, KeyProbe::Ok);
}

#[tokio::test]
async fn horizon_zero_keeps_every_table() {
    let fx = Fx::with_pool().await;
    let (bucket, credential) = seat(&fx, "claude-pool-01").await;
    lease(&fx, bucket, credential, None, "released", Some(900)).await;
    marker(&fx, "sandbox.state", 1, 900).await;
    remove_ago(&fx, bucket, 900).await;
    let cfg = RetentionConfig {
        threads_pool_lease_days: 0,
        threads_processed_event_days: 0,
        threads_pool_credential_days: 0,
        ..RetentionConfig::approved()
    };
    let report = run(&fx, &cfg).await;
    assert!(
        report.pool_lease.kept && report.processed_event.kept,
        "{report:?}"
    );
    assert_eq!(report.pool_credential_blanked, 0);
    assert_eq!(leases(&fx).await.len(), 1);
    assert_eq!(markers(&fx).await.len(), 1);
    assert!(sealed(&fx, credential).await.0 > 0);
}
