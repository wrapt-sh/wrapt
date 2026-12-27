//! The `files.sweep` job (plan task 9): expiry of abandoned uploads, settling of crashed
//! attempts and the ledger drain, run through the real job runner with a manual clock. Garage
//! where the plan says so, the versioned in-memory store elsewhere.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use sqlx::Row;
use support::service::{World, pdf, register};
use support::sweeper::Sweeper;
use support::{ALICE, ROOT};
use uuid::Uuid;
use wrapt_files::FilesPrivacy;
use wrapt_files::testing::HookPoint;
use wrapt_files_api::{CompletedPart, FilesError};

const SETTLE: i64 = 3600;
const DAY: i64 = 86_400;

async fn snapshot(w: &World) -> Vec<String> {
    let mut all = Vec::new();
    for table in ["object", "upload", "attempt", "cleanup"] {
        let sql = format!("SELECT to_jsonb(t)::text FROM files.{table} t ORDER BY 1");
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .fetch_all(w.pool())
            .await
            .unwrap();
        all.extend(rows.iter().map(|r| r.get::<String, _>(0)));
    }
    all
}

async fn mpu_of(w: &World, id: Uuid) -> String {
    sqlx::query_scalar("SELECT multipart_id FROM files.upload WHERE object_id = $1")
        .bind(id)
        .fetch_one(w.pool())
        .await
        .unwrap()
}

/// `(purge_claimed_at set, purged_at set, legal_hold)` of a row.
async fn purge_state(w: &World, id: Uuid) -> (bool, bool, bool) {
    let r = sqlx::query(
        "SELECT purge_claimed_at IS NOT NULL AS claimed, purged_at IS NOT NULL AS purged, \
         legal_hold FROM files.object WHERE id = $1",
    )
    .bind(id)
    .fetch_one(w.pool())
    .await
    .unwrap();
    (r.get("claimed"), r.get("purged"), r.get("legal_hold"))
}

/// `FilesPrivacy::schedule_deleted` for everything deleted so far.
async fn schedule_deleted(w: &World) {
    FilesPrivacy::new(w.deps.clone())
        .schedule_deleted(&w.system_cx(), w.now(), &[])
        .await
        .unwrap();
}

/// A ready, then soft-deleted file; returns its id and published key.
async fn deleted_file(w: &World, owner: &support::Entity) -> (Uuid, String) {
    let t = w
        .svc
        .register_upload(
            &w.cx(ALICE),
            register(owner, "a.pdf", "application/pdf", 40),
        )
        .await
        .unwrap();
    w.put_single(&t, pdf(40)).await;
    w.svc
        .complete_upload(&w.cx(ALICE), t.upload_id, vec![])
        .await
        .unwrap();
    let key = w.key_of(t.upload_id).await;
    w.svc.delete(&w.cx(ALICE), t.upload_id).await.unwrap();
    // the staging entry (URL expiry + settle) is due by now; the deleted content is not
    // scheduled until `expire` (here `schedule_deleted`) runs
    w.advance(2 * SETTLE + 1);
    (t.upload_id, key)
}

/// The ledger rows that schedule deleted content.
async fn content_entries(w: &World) -> usize {
    w.ledger()
        .await
        .iter()
        .filter(|l| l.reason == "deleted")
        .count()
}

// ------------------------------------------------------------------ expiry and drain

async fn abandoned_single(w: World) {
    let sweeper = Sweeper::new(&w).await;
    let task = w.task().await;
    let t = w
        .svc
        .register_upload(
            &w.cx(ALICE),
            register(&task, "a.pdf", "application/pdf", 40),
        )
        .await
        .unwrap();
    w.put_single(&t, pdf(40)).await;
    let staging = w.key_of(t.upload_id).await;

    // before the expiry the upload is kept
    w.advance(DAY - 1);
    let report = sweeper.run(&w).await;
    assert_eq!(report.completed, 1);
    assert_eq!(w.row(t.upload_id).await.1, "pending");
    assert!(w.upload_row_exists(t.upload_id).await);
    assert!(w.ledger().await.is_empty());
    assert!(w.exists(&staging).await);

    // at the expiry it becomes a tombstone and its key is ledgered for after `settle`
    w.advance(1);
    sweeper.run(&w).await;
    assert_eq!(w.row(t.upload_id).await.1, "deleted");
    assert!(!w.upload_row_exists(t.upload_id).await);
    let ledger = w.ledger().await;
    assert_eq!(ledger.len(), 1);
    assert_eq!(ledger[0].key, staging);
    assert_eq!(ledger[0].reason, "expired");
    assert_eq!(ledger[0].object_id, Some(t.upload_id));
    assert_eq!(
        ledger[0].not_before.as_jiff(),
        w.now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(SETTLE))
            .unwrap()
    );
    assert!(w.exists(&staging).await, "a write may still be in flight");

    // after `settle` the ledger is drained
    w.advance(SETTLE - 1);
    sweeper.run(&w).await;
    assert!(w.exists(&staging).await);
    w.advance(1);
    sweeper.run(&w).await;
    assert!(!w.exists(&staging).await);
    assert!(w.ledger().await.is_empty());

    // a rerun is a no-op
    let before = snapshot(&w).await;
    sweeper.run(&w).await;
    assert_eq!(snapshot(&w).await, before);
}

#[tokio::test]
async fn an_abandoned_single_upload_is_expired_and_its_staging_object_deleted() {
    abandoned_single(World::memory().await).await;
}

#[tokio::test]
async fn an_abandoned_single_upload_is_cleaned_up_in_garage() {
    let Some(w) = World::garage().await else {
        return;
    };
    abandoned_single(w).await;
}

/// `size` bytes in two parts: a full part of `part` bytes and the rest.
async fn registered_multipart(
    w: &World,
    part: usize,
    size: u64,
) -> (support::Entity, wrapt_files_api::UploadTicket, String) {
    let task = w.task().await;
    let t = w
        .svc
        .register_upload(
            &w.cx(ALICE),
            register(&task, "big.bin", "application/octet-stream", size),
        )
        .await
        .unwrap();
    assert_eq!(t.part_size, part as u64);
    let key = w.key_of(t.upload_id).await;
    (task, t, key)
}

async fn abandoned_multipart(w: World, part: usize, size: u64) {
    let sweeper = Sweeper::new(&w).await;
    let (_task, t, key) = registered_multipart(&w, part, size).await;
    let mpu = mpu_of(&w, t.upload_id).await;
    w.put_part(&t.parts[0], pdf(part)).await;
    assert_eq!(
        w.store
            .list_parts(&w.bucket, &key, &mpu)
            .await
            .unwrap()
            .len(),
        1
    );

    w.advance(DAY);
    sweeper.run(&w).await;
    assert_eq!(w.row(t.upload_id).await.1, "deleted");
    let ledger = w.ledger().await;
    assert_eq!(ledger.len(), 1);
    assert_eq!(ledger[0].key, key);
    assert_eq!(ledger[0].multipart_id.as_deref(), Some(mpu.as_str()));
    assert_eq!(ledger[0].reason, "expired");
    // the upload was aborted at once
    assert!(
        w.store.list_parts(&w.bucket, &key, &mpu).await.is_err(),
        "the multipart upload is aborted"
    );

    w.advance(SETTLE);
    sweeper.run(&w).await;
    assert!(w.ledger().await.is_empty());
    assert!(!w.upload_row_exists(t.upload_id).await);
    assert!(!w.exists(&key).await);
    assert!(w.store.list_parts(&w.bucket, &key, &mpu).await.is_err());
}

#[tokio::test]
async fn an_abandoned_multipart_upload_is_aborted_and_ledgered() {
    abandoned_multipart(World::memory().await, 100, 250).await;
}

#[tokio::test]
async fn an_abandoned_multipart_upload_is_cleaned_up_in_garage() {
    let Some(w) = World::garage().await else {
        return;
    };
    abandoned_multipart(w, 5 * 1024 * 1024, 5 * 1024 * 1024 + 7).await;
}

async fn multipart_completed_before_a_crash(w: World, part: usize, size: u64) {
    let sweeper = Sweeper::new(&w).await;
    let (_task, t, key) = registered_multipart(&w, part, size).await;
    let mpu = mpu_of(&w, t.upload_id).await;
    let data = pdf(usize::try_from(size).unwrap());
    let mut parts = Vec::new();
    for (i, p) in t.parts.iter().enumerate() {
        let from = i * part;
        let to = (from + part).min(data.len());
        let etag = w.put_part(p, data[from..to].to_vec()).await;
        parts.push(CompletedPart { n: p.n, etag });
    }
    // the store finalised the object, then the service crashed before recording anything
    w.store
        .complete_multipart(&w.bucket, &key, &mpu, &parts)
        .await
        .unwrap();
    assert!(w.exists(&key).await);

    w.advance(DAY);
    sweeper.run(&w).await;
    assert_eq!(w.row(t.upload_id).await.1, "deleted");
    assert!(w.exists(&key).await, "kept until settle");
    w.advance(SETTLE);
    sweeper.run(&w).await;
    assert!(!w.exists(&key).await);
    assert!(w.ledger().await.is_empty());
}

#[tokio::test]
async fn a_multipart_upload_the_store_completed_before_a_crash_is_removed() {
    multipart_completed_before_a_crash(World::memory().await, 100, 250).await;
}

#[tokio::test]
async fn a_multipart_upload_completed_in_garage_before_a_crash_is_removed() {
    let Some(w) = World::garage().await else {
        return;
    };
    multipart_completed_before_a_crash(w, 5 * 1024 * 1024, 5 * 1024 * 1024 + 7).await;
}

#[tokio::test]
async fn a_copy_in_flight_across_the_expiry_is_cleaned_up() {
    let w = World::memory_with(|c| c.upload_ttl_s = 600).await;
    let sweeper = Sweeper::new(&w).await;
    let task = w.task().await;
    let t = w
        .svc
        .register_upload(
            &w.cx(ALICE),
            register(&task, "a.pdf", "application/pdf", 40),
        )
        .await
        .unwrap();
    w.put_single(&t, pdf(40)).await;

    // the attempt's copy reads its source and then waits
    let reached = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    {
        let (reached, release) = (reached.clone(), release.clone());
        w.memory_store().on(HookPoint::CopyAfterRead, move |_, _| {
            let (reached, release) = (reached.clone(), release.clone());
            Box::pin(async move {
                reached.notify_one();
                release.notified().await;
            })
        });
    }
    let (svc, cx, id) = (w.svc.clone(), w.cx(ALICE), t.upload_id);
    let completion = tokio::spawn(async move { svc.complete_upload(&cx, id, vec![]).await });
    tokio::time::timeout(std::time::Duration::from_secs(20), reached.notified())
        .await
        .expect("the copy never started");
    assert_eq!(w.attempts().await.len(), 1);

    // the upload expires while the copy is in flight
    w.advance(600);
    sweeper.run(&w).await;
    assert_eq!(w.row(id).await.1, "deleted");
    assert_eq!(
        w.attempts().await.len(),
        1,
        "a young attempt is not settled"
    );

    // the copy then writes its destination; the completion is a loser
    release.notify_one();
    let outcome = completion.await.unwrap();
    assert_eq!(outcome, Err(FilesError::NotFound));
    let ledger = w.ledger().await;
    assert!(w.attempts().await.is_empty());
    assert!(
        ledger.iter().any(|l| l.reason == "superseded"),
        "the attempt key is ledgered: {ledger:?}"
    );

    w.advance(SETTLE + 1);
    sweeper.run(&w).await;
    let left: Vec<String> = w
        .memory_store()
        .keys(&w.bucket)
        .into_iter()
        .filter(|k| k.contains(&id.to_string()))
        .collect();
    assert!(left.is_empty(), "no object of the file survives: {left:?}");
    assert!(w.ledger().await.is_empty());
}

#[tokio::test]
async fn a_crashed_attempt_is_settled_only_after_settle() {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let task = w.task().await;
    let t = w
        .svc
        .register_upload(
            &w.cx(ALICE),
            register(&task, "a.pdf", "application/pdf", 40),
        )
        .await
        .unwrap();
    w.put_single(&t, pdf(40)).await;
    let gates = support::service::Gates::on_attempt_heads(w.memory_store(), 1);
    let (svc, cx, id) = (w.svc.clone(), w.cx(ALICE), t.upload_id);
    let completion = tokio::spawn(async move { svc.complete_upload(&cx, id, vec![]).await });
    gates.wait_reached(0).await;
    // the process dies after the copy was written
    completion.abort();
    let _ = completion.await;
    let attempts = w.attempts().await;
    assert_eq!(attempts.len(), 1);
    let attempt_key = attempts[0].clone();
    assert!(w.exists(&attempt_key).await);

    w.advance(SETTLE - 1);
    sweeper.run(&w).await;
    assert_eq!(w.attempts().await, std::slice::from_ref(&attempt_key));
    assert!(w.exists(&attempt_key).await);

    w.advance(1);
    sweeper.run(&w).await;
    assert!(w.attempts().await.is_empty());
    assert!(!w.exists(&attempt_key).await);
    assert!(w.ledger().await.is_empty());
    assert_eq!(w.row(id).await.1, "pending", "the upload itself lives on");
}

#[tokio::test]
async fn a_part_that_lands_after_the_abort_is_removed_by_a_later_run() {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let (_task, t, key) = registered_multipart(&w, 100, 250).await;
    let mpu = mpu_of(&w, t.upload_id).await;
    w.put_part(&t.parts[0], pdf(100)).await;

    w.advance(DAY);
    sweeper.run(&w).await; // expires and aborts
    assert!(w.store.list_parts(&w.bucket, &key, &mpu).await.is_err());

    // during the drain's own abort another part lands (S3 lets an in-flight part finish)
    let armed = Arc::new(AtomicBool::new(true));
    {
        let memory = w.memory_store().clone();
        let (armed, bucket, key, mpu) = (armed.clone(), w.bucket.clone(), key.clone(), mpu.clone());
        w.memory_store().on(HookPoint::AbortAfter, move |_, _| {
            let late = armed.swap(false, Ordering::SeqCst);
            if late {
                memory.allow_part_after_abort();
                memory.put_part(&bucket, &key, &mpu, 2, pdf(100)).unwrap();
            }
            Box::pin(async {})
        });
    }
    w.advance(SETTLE);
    sweeper.run(&w).await;
    assert_eq!(
        w.ledger().await.len(),
        1,
        "the entry survives the first drain"
    );
    assert_eq!(
        w.store
            .list_parts(&w.bucket, &key, &mpu)
            .await
            .unwrap()
            .len(),
        1,
        "the late part brought the upload back"
    );

    sweeper.run(&w).await;
    assert!(
        w.ledger().await.is_empty(),
        "the entry goes with the upload"
    );
    assert!(w.store.list_parts(&w.bucket, &key, &mpu).await.is_err());
    assert!(!w.exists(&key).await);
}

#[tokio::test]
async fn a_failing_store_delete_keeps_the_entry_for_the_next_run() {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let task = w.task().await;
    let t = w
        .svc
        .register_upload(
            &w.cx(ALICE),
            register(&task, "a.pdf", "application/pdf", 40),
        )
        .await
        .unwrap();
    w.put_single(&t, pdf(40)).await;
    let staging = w.key_of(t.upload_id).await;
    w.advance(DAY);
    sweeper.run(&w).await;
    w.advance(SETTLE);
    w.memory_store().fail_deletes(true);
    let report = sweeper.run(&w).await;
    assert_eq!(report.completed, 0);
    assert_eq!(report.pending.len(), 1, "the failing run is retried later");
    assert_eq!(w.ledger().await.len(), 1);
    assert!(w.exists(&staging).await);
    w.memory_store().fail_deletes(false);
    sweeper.run(&w).await;
    assert!(w.ledger().await.is_empty());
    assert!(!w.exists(&staging).await);
}

#[tokio::test]
async fn no_transaction_is_open_while_the_sweeper_calls_the_store() {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let task = w.task().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let open = Arc::new(AtomicUsize::new(0));
    for point in [HookPoint::AbortAfter, HookPoint::DeleteAfter] {
        let (pool, calls, open) = (w.pool().clone(), calls.clone(), open.clone());
        w.memory_store().on(point, move |_, _| {
            let (pool, calls, open) = (pool.clone(), calls.clone(), open.clone());
            Box::pin(async move {
                let rows: Vec<String> = sqlx::query_scalar(
                    r#"SELECT usename || ': ' || coalesce(query, '') FROM pg_stat_activity
                       WHERE datname = current_database() AND pid <> pg_backend_pid()
                         AND state LIKE 'idle in transaction%'
                         AND query LIKE '%ROLE "harness_files"%'"#,
                )
                .fetch_all(&pool)
                .await
                .unwrap();
                let n = rows.len() as i64;
                calls.fetch_add(1, Ordering::SeqCst);
                open.fetch_add(usize::try_from(n).unwrap(), Ordering::SeqCst);
            })
        });
    }
    // an expired multipart upload (abort, then delete) and a purged file (claim, then delete)
    let (_t2, t, _key) = registered_multipart(&w, 100, 250).await;
    w.put_part(&t.parts[0], pdf(100)).await;
    let (_id, _key) = deleted_file(&w, &task).await;
    schedule_deleted(&w).await;
    w.advance(DAY + SETTLE);
    sweeper.run(&w).await;
    sweeper.run(&w).await;
    assert!(calls.load(Ordering::SeqCst) >= 4, "the hooks ran");
    assert_eq!(open.load(Ordering::SeqCst), 0, "a transaction was open");
}

// ------------------------------------------------------------------ purging published bytes

#[tokio::test]
async fn a_hold_placed_before_the_drain_keeps_the_content() {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let task = w.task().await;
    let (id, key) = deleted_file(&w, &task).await;
    schedule_deleted(&w).await;
    assert_eq!(content_entries(&w).await, 1);
    w.svc.set_legal_hold(&w.cx(ROOT), id, true).await.unwrap();

    sweeper.run(&w).await;
    assert!(w.exists(&key).await, "the hold wins");
    assert!(w.ledger().await.is_empty(), "the entry is dropped");
    assert_eq!(purge_state(&w, id).await, (false, false, true));
}

#[tokio::test]
async fn a_hold_after_the_claim_is_refused_and_the_next_run_finishes_the_purge() {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let task = w.task().await;
    let (id, key) = deleted_file(&w, &task).await;
    schedule_deleted(&w).await;

    // the claim commits, then the store delete fails
    w.memory_store().fail_deletes(true);
    let report = sweeper.run(&w).await;
    assert_eq!(report.pending.len(), 1);
    assert_eq!(purge_state(&w, id).await, (true, false, false));
    assert_eq!(content_entries(&w).await, 1);
    let held = w.svc.set_legal_hold(&w.cx(ROOT), id, true).await;
    assert!(matches!(held, Err(FilesError::Conflict(_))), "{held:?}");

    w.memory_store().fail_deletes(false);
    sweeper.run(&w).await;
    assert!(!w.exists(&key).await);
    assert_eq!(purge_state(&w, id).await, (true, true, false));
    assert!(w.ledger().await.is_empty());
}

#[tokio::test]
async fn a_failure_between_the_store_delete_and_the_record_is_recovered() {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let task = w.task().await;
    let (id, key) = deleted_file(&w, &task).await;
    schedule_deleted(&w).await;

    // the store deleted the object and the answer was lost: the claim and the entry remain
    w.memory_store().lose_delete_acks(true);
    sweeper.run(&w).await;
    assert!(!w.exists(&key).await);
    assert_eq!(purge_state(&w, id).await, (true, false, false));
    assert_eq!(content_entries(&w).await, 1);
    let held = w.svc.set_legal_hold(&w.cx(ROOT), id, true).await;
    assert!(matches!(held, Err(FilesError::Conflict(_))), "{held:?}");

    w.memory_store().lose_delete_acks(false);
    sweeper.run(&w).await;
    assert_eq!(purge_state(&w, id).await, (true, true, false));
    assert!(w.ledger().await.is_empty());
}

#[tokio::test]
async fn a_hold_and_a_purge_claim_racing_end_in_one_state_never_both() {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let task = w.task().await;
    for _ in 0..8 {
        let (id, key) = deleted_file(&w, &task).await;
        schedule_deleted(&w).await;
        let root = w.cx(ROOT);
        let hold = w.svc.set_legal_hold(&root, id, true);
        let (held, _report) = tokio::join!(hold, sweeper.run(&w));
        let (claimed, purged, hold_set) = purge_state(&w, id).await;
        assert!(!(claimed && hold_set), "a hold on claimed content");
        match held {
            Ok(_) => {
                assert!(hold_set && !claimed && !purged);
                assert!(w.exists(&key).await, "held content survives");
            }
            Err(FilesError::Conflict(_)) => {
                assert!(claimed && purged && !hold_set);
                assert!(!w.exists(&key).await);
            }
            Err(other) => panic!("unexpected {other:?}"),
        }
        assert!(w.ledger().await.is_empty());
    }
}

#[tokio::test]
async fn auxiliary_cleanup_is_not_a_purge() {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let task = w.task().await;
    let t = w
        .svc
        .register_upload(
            &w.cx(ALICE),
            register(&task, "a.pdf", "application/pdf", 40),
        )
        .await
        .unwrap();
    w.put_single(&t, pdf(40)).await;
    w.svc
        .complete_upload(&w.cx(ALICE), t.upload_id, vec![])
        .await
        .unwrap();
    let key = w.key_of(t.upload_id).await;
    let staging = format!("incoming/{}", t.upload_id);
    assert_eq!(w.ledger_keys().await, std::slice::from_ref(&staging));
    w.svc.delete(&w.cx(ALICE), t.upload_id).await.unwrap();

    // the staging entry is due (URL expiry + settle) and drained: nothing is purged
    w.advance(2 * SETTLE);
    sweeper.run(&w).await;
    assert!(w.ledger().await.is_empty());
    assert!(w.exists(&key).await, "the published object is untouched");
    assert_eq!(purge_state(&w, t.upload_id).await, (false, false, false));

    // `expire` schedules the content; the next drain purges it
    schedule_deleted(&w).await;
    sweeper.run(&w).await;
    assert!(!w.exists(&key).await);
    assert_eq!(purge_state(&w, t.upload_id).await, (true, true, false));
}

#[tokio::test]
async fn deleted_content_is_purged_from_garage() {
    let Some(w) = World::garage().await else {
        return;
    };
    let sweeper = Sweeper::new(&w).await;
    let task = w.task().await;
    let (id, key) = deleted_file(&w, &task).await;
    assert!(w.exists(&key).await);
    schedule_deleted(&w).await;
    sweeper.run(&w).await;
    assert!(!w.exists(&key).await);
    assert_eq!(purge_state(&w, id).await, (true, true, false));
}

// ------------------------------------------------------------------ review findings

#[tokio::test]
async fn hold_is_refused_on_an_expired_never_published_upload() {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let (_task, t, key) = registered_multipart(&w, 100, 250).await;
    let mpu = mpu_of(&w, t.upload_id).await;
    let data = pdf(250);
    let mut parts = Vec::new();
    for (i, p) in t.parts.iter().enumerate() {
        let from = i * 100;
        let to = (from + 100).min(data.len());
        let etag = w.put_part(p, data[from..to].to_vec()).await;
        parts.push(CompletedPart { n: p.n, etag });
    }
    // the store finalised the object, then the service crashed before publishing it
    w.store
        .complete_multipart(&w.bucket, &key, &mpu, &parts)
        .await
        .unwrap();
    w.advance(DAY);
    sweeper.run(&w).await;
    assert_eq!(w.row(t.upload_id).await.1, "deleted");

    // a never published tombstone has no content to protect: the hold is refused
    let held = w.svc.set_legal_hold(&w.cx(ROOT), t.upload_id, true).await;
    assert!(matches!(held, Err(FilesError::Conflict(_))), "{held:?}");
    assert!(!purge_state(&w, t.upload_id).await.2, "the hold stays off");

    w.advance(SETTLE);
    sweeper.run(&w).await;
    assert!(!w.exists(&key).await, "the drain removes the bytes");
    assert!(w.ledger().await.is_empty());
}

#[tokio::test]
async fn a_completion_whose_attempt_was_settled_does_not_publish() {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let task = w.task().await;
    let t = w
        .svc
        .register_upload(
            &w.cx(ALICE),
            register(&task, "a.pdf", "application/pdf", 40),
        )
        .await
        .unwrap();
    w.put_single(&t, pdf(40)).await;
    let staging = w.key_of(t.upload_id).await;
    let gates = support::service::Gates::on_attempt_reads(w.memory_store(), 1);
    let (svc, cx, id) = (w.svc.clone(), w.cx(ALICE), t.upload_id);
    let completion = tokio::spawn(async move { svc.complete_upload(&cx, id, vec![]).await });
    // the attempt copied and verified its bytes and waits before it publishes
    gates.wait_reached(0).await;
    let attempts = w.attempts().await;
    assert_eq!(attempts.len(), 1);
    let attempt_key = attempts[0].clone();

    // the sweeper settles the attempt into the ledger and deletes its key
    w.advance(SETTLE);
    sweeper.run(&w).await;
    assert!(w.attempts().await.is_empty(), "the attempt was settled");
    assert!(!w.exists(&attempt_key).await);

    gates.release(0);
    let outcome = completion.await.unwrap();
    assert!(
        matches!(outcome, Err(FilesError::Conflict(_))),
        "an attempt the sweeper retired must not win: {outcome:?}"
    );
    let (key, status) = w.row(id).await;
    assert_eq!(status, "pending");
    assert_eq!(key, staging, "nothing is published under the retired key");

    // a retry publishes a readable file that survives the ledger drain
    w.svc
        .complete_upload(&w.cx(ALICE), id, vec![])
        .await
        .unwrap();
    let (key, status) = w.row(id).await;
    assert_eq!(status, "ready");
    assert_ne!(key, attempt_key);
    w.advance(2 * SETTLE + 1);
    sweeper.run(&w).await;
    assert_eq!(w.object(&key).await.unwrap(), pdf(40));
    assert!(w.ledger().await.is_empty());
}
