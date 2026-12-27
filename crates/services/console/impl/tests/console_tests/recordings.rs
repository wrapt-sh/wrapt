//! Immutable recording registration, publication and retention (AG4 G3).
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;
use support::*;
use wrapt_console::{ConsoleService, RecordingStore};
use wrapt_console_api::dto::RecordingState;
use wrapt_core::time::{Clock, Timestamp};

/// The instant `days` before the world's now.
fn cutoff_days(w: &World, days: i64) -> Timestamp {
    Timestamp::from_jiff(
        w.clock
            .now()
            .as_jiff()
            .checked_sub(jiff::SignedDuration::from_secs(days * 86400))
            .unwrap(),
    )
}

/// A completed chunk of the registered thread; returns its request.
async fn completed(w: &World) -> wrapt_console_api::dto::RecordingRegister {
    let req = w.registration();
    let staging = w
        .svc
        .register_chunk(&w.gateway(), req.clone())
        .await
        .unwrap()
        .staging_key
        .unwrap();
    w.store.put(&staging, b"hello".to_vec());
    w.svc
        .complete_chunk(&w.gateway(), req.recording_id, 0, &staging)
        .await
        .unwrap();
    req
}

async fn move_to_thread(w: &World, req: &wrapt_console_api::dto::RecordingRegister, t: uuid::Uuid) {
    sqlx::query("UPDATE console.recording SET thread_id = $1 WHERE recording_id = $2")
        .bind(t)
        .bind(req.recording_id)
        .execute(w.test.admin())
        .await
        .unwrap();
}

async fn chunks(w: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM console.recording")
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn recording_requires_registered_machine_seen_within_24h_without_a_viewer() {
    let w = World::new().await;
    let req = w.registration();
    assert_eq!(
        w.svc
            .register_chunk(&w.gateway(), req.clone())
            .await
            .unwrap_err()
            .code(),
        "unknown_machine"
    );
    w.tunnel().await;
    *w.access.machine.write().unwrap() = "machine-2".into();
    w.advance(23 * 3600);
    let reply = w
        .svc
        .register_chunk(&w.gateway(), req.clone())
        .await
        .unwrap();
    assert_eq!(reply.state, RecordingState::Pending);
    assert!(
        reply
            .staging_key
            .unwrap()
            .starts_with("incoming/recordings/")
    );
    w.advance(2 * 3600);
    assert_eq!(
        w.svc
            .register_chunk(&w.gateway(), req)
            .await
            .unwrap_err()
            .code(),
        "unknown_machine"
    );
}

#[tokio::test]
async fn recording_binding_and_digest_conflicts_audit_without_changing_stored_state() {
    let w = World::new().await;
    w.tunnel().await;
    let req = w.registration();
    w.svc
        .register_chunk(&w.gateway(), req.clone())
        .await
        .unwrap();
    for field in [
        "thread", "sandbox", "machine", "window", "pane", "bytes", "sha256",
    ] {
        let mut changed = req.clone();
        match field {
            "thread" => changed.thread_key = "TH-2".into(),
            "sandbox" => changed.sandbox_id = "other".into(),
            "machine" => changed.machine_id = "other".into(),
            "window" => changed.window = "agent".into(),
            "pane" => changed.pane = "%2".into(),
            "bytes" => changed.bytes = 6,
            _ => changed.sha256 = digest(b"other"),
        }
        let error = w
            .svc
            .register_chunk(&w.gateway(), changed)
            .await
            .unwrap_err();
        // Existing immutable bindings also fence forged thread and machine identities.
        assert!(
            ["recording_conflict", "unknown_machine"].contains(&error.code()),
            "{field}: {error}"
        );
    }
    let rows = w.audits("console.recording.conflict").await;
    assert_eq!(rows.len(), 7);
    let row: (String, String, i64, String, String) =
        sqlx::query_as("SELECT \"window\", pane, bytes, sha256, state FROM console.recording")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(
        row,
        ("shell".into(), "%1".into(), 5, req.sha256, "pending".into())
    );
}

#[tokio::test]
async fn recording_ready_retries_never_receive_urls_and_concurrent_completes_copy_once() {
    let w = World::new().await;
    w.tunnel().await;
    let req = w.registration();
    let first = w
        .svc
        .register_chunk(&w.gateway(), req.clone())
        .await
        .unwrap();
    let second = w
        .svc
        .register_chunk(&w.gateway(), req.clone())
        .await
        .unwrap();
    assert_ne!(first.staging_key, second.staging_key);
    for reply in [&first, &second] {
        assert!(
            reply
                .upload_url
                .as_ref()
                .unwrap()
                .contains("incoming/recordings/")
        );
    }
    let staging = first.staging_key.unwrap();
    w.store.put(&staging, b"hello".to_vec());
    let gate = w.gateway();
    let (a, b) = tokio::join!(
        w.svc
            .complete_chunk(&gate, req.recording_id, req.seq, &staging),
        w.svc
            .complete_chunk(&gate, req.recording_id, req.seq, &staging)
    );
    assert_eq!(a.unwrap().state, RecordingState::Ready);
    assert_eq!(b.unwrap().state, RecordingState::Ready);
    assert_eq!(w.store.copies(), 1);
    assert_eq!(w.store.get(&final_key(&req)).unwrap(), b"hello");
    let reply = w.svc.register_chunk(&gate, req).await.unwrap();
    assert_eq!(reply.state, RecordingState::Ready);
    assert!(reply.upload_url.is_none());
    assert!(reply.staging_key.is_none());
}

#[tokio::test]
async fn recording_complete_recovers_matching_final_object_left_pending_after_copy() {
    let w = World::new().await;
    w.tunnel().await;
    let req = w.registration();
    let staging = w
        .svc
        .register_chunk(&w.gateway(), req.clone())
        .await
        .unwrap()
        .staging_key
        .unwrap();
    w.store.put(&staging, b"hello".to_vec());
    // Simulate a successful copy followed by a crash before the ready update commits.
    w.store.sha256(&staging).await.unwrap();
    w.store.copy(&staging, &final_key(&req)).await.unwrap();
    let state: String =
        sqlx::query_scalar("SELECT state FROM console.recording WHERE recording_id=$1")
            .bind(req.recording_id)
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(state, "pending");

    for _ in 0..2 {
        let reply = w
            .svc
            .complete_chunk(&w.gateway(), req.recording_id, req.seq, &staging)
            .await
            .expect("matching final evidence must recover a pending completion");
        assert_eq!(reply.state, RecordingState::Ready);
        assert!(reply.upload_url.is_none());
        assert!(reply.staging_key.is_none());
    }
    let row: (String, Option<wrapt_core::Timestamp>) =
        sqlx::query_as("SELECT state, completed_at FROM console.recording WHERE recording_id=$1")
            .bind(req.recording_id)
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(row, ("ready".into(), Some(w.cx().now())));
    assert_eq!(w.store.get(&final_key(&req)).unwrap(), b"hello");
    assert_eq!(
        w.store.copies(),
        1,
        "recovery must not copy over final evidence"
    );
    assert!(w.audits("console.recording.conflict").await.is_empty());
}

#[tokio::test]
async fn recording_complete_rejects_mismatched_final_object_and_audits_conflict() {
    let w = World::new().await;
    w.tunnel().await;
    for evidence in [b"wrong".to_vec(), b"wrong size".to_vec()] {
        let req = w.registration();
        let staging = w
            .svc
            .register_chunk(&w.gateway(), req.clone())
            .await
            .unwrap()
            .staging_key
            .unwrap();
        w.store.put(&staging, b"hello".to_vec());
        w.store.put(&final_key(&req), evidence.clone());
        let error = w
            .svc
            .complete_chunk(&w.gateway(), req.recording_id, req.seq, &staging)
            .await
            .unwrap_err();
        assert_eq!(error.status(), 409);
        assert_eq!(error.code(), "recording_conflict");
        let row: (String, bool) = sqlx::query_as(
            "SELECT state, completed_at IS NULL FROM console.recording WHERE recording_id=$1",
        )
        .bind(req.recording_id)
        .fetch_one(w.test.admin())
        .await
        .unwrap();
        assert_eq!(row, ("pending".into(), true));
        assert_eq!(w.store.get(&final_key(&req)).unwrap(), evidence);
        assert!(
            w.audits("console.recording.conflict")
                .await
                .contains(&serde_json::json!({"recording_id":req.recording_id,"seq":req.seq}))
        );
    }
    assert_eq!(w.audits("console.recording.conflict").await.len(), 2);
    assert_eq!(w.store.copies(), 0);
}

#[tokio::test]
async fn recording_wrong_size_digest_unissued_staging_and_existing_final_are_refused() {
    let w = World::new().await;
    w.tunnel().await;
    for bytes in [b"wrong size".to_vec(), b"wrong".to_vec()] {
        let req = w.registration();
        let staging = w
            .svc
            .register_chunk(&w.gateway(), req.clone())
            .await
            .unwrap()
            .staging_key
            .unwrap();
        w.store.put(&staging, bytes);
        assert_eq!(
            w.svc
                .complete_chunk(&w.gateway(), req.recording_id, 0, &staging)
                .await
                .unwrap_err()
                .status(),
            409
        );
        assert!(w.store.head(&final_key(&req)).await.unwrap().is_none());
    }
    let req = w.registration();
    let staging = w
        .svc
        .register_chunk(&w.gateway(), req.clone())
        .await
        .unwrap()
        .staging_key
        .unwrap();
    w.store.put(&staging, b"hello".to_vec());
    for other in ["recordings/final", "incoming/recordings/not-issued"] {
        w.store.put(other, b"hello".to_vec());
        assert_eq!(
            w.svc
                .complete_chunk(&w.gateway(), req.recording_id, 0, other)
                .await
                .unwrap_err()
                .status(),
            409
        );
    }
    w.store.put(&final_key(&req), b"evidence".to_vec());
    assert_eq!(
        w.svc
            .complete_chunk(&w.gateway(), req.recording_id, 0, &staging)
            .await
            .unwrap_err()
            .code(),
        "recording_conflict"
    );
    assert_eq!(w.store.get(&final_key(&req)).unwrap(), b"evidence");
    assert_eq!(w.store.copies(), 0);
}

#[tokio::test]
async fn recording_purge_is_idempotent_and_removes_only_expired_rows_and_objects() {
    let w = World::new().await;
    w.tunnel().await;
    let expired = w.registration();
    let staging = w
        .svc
        .register_chunk(&w.gateway(), expired.clone())
        .await
        .unwrap()
        .staging_key
        .unwrap();
    w.store.put(&staging, b"hello".to_vec());
    w.svc
        .complete_chunk(&w.gateway(), expired.recording_id, 0, &staging)
        .await
        .unwrap();
    w.advance(366 * 86400);
    w.tunnel().await;
    let recent = w.registration();
    let recent_staging = w
        .svc
        .register_chunk(&w.gateway(), recent.clone())
        .await
        .unwrap()
        .staging_key
        .unwrap();
    w.store.put(&recent_staging, b"hello".to_vec());
    w.svc
        .complete_chunk(&w.gateway(), recent.recording_id, 0, &recent_staging)
        .await
        .unwrap();
    let cx = wrapt_core::Ctx::system("purge-test", w.clock.clone());
    let cutoff = cutoff_days(&w, 365);
    assert_eq!(w.svc.purge_recordings(&cx, cutoff, &[]).await.unwrap(), 1);
    assert_eq!(w.svc.purge_recordings(&cx, cutoff, &[]).await.unwrap(), 0);
    assert!(w.store.get(&final_key(&expired)).is_none());
    assert!(w.store.get(&final_key(&recent)).is_some());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM console.recording")
            .fetch_one(w.test.admin())
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn recording_without_storage_answers_storage_unavailable() {
    let w = World::new().await;
    let mut deps = w.deps.clone();
    deps.store = None;
    let svc = ConsoleService::new(deps).unwrap();
    assert_eq!(
        svc.register_chunk(&w.gateway(), w.registration())
            .await
            .unwrap_err()
            .code(),
        "storage_unavailable"
    );
}

#[tokio::test]
async fn recording_never_acknowledges_a_copy_with_different_bytes() {
    let w = World::new().await;
    w.tunnel().await;
    let req = w.registration();
    let staging = w
        .svc
        .register_chunk(&w.gateway(), req.clone())
        .await
        .unwrap()
        .staging_key
        .unwrap();
    w.store.put(&staging, b"hello".to_vec());
    w.store.replace_next_copy(b"wrong".to_vec());
    assert_eq!(
        w.svc
            .complete_chunk(&w.gateway(), req.recording_id, 0, &staging)
            .await
            .unwrap_err()
            .code(),
        "recording_conflict"
    );
    assert!(w.store.get(&final_key(&req)).is_none());
    let state: String =
        sqlx::query_scalar("SELECT state FROM console.recording WHERE recording_id=$1")
            .bind(req.recording_id)
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(state, "pending");
}

#[tokio::test]
async fn age_purge_skips_chunks_of_held_threads() {
    let w = World::new().await;
    w.tunnel().await;
    let free = completed(&w).await;
    let frozen = completed(&w).await;
    let frozen_thread = uuid::Uuid::from_u128(202);
    move_to_thread(&w, &frozen, frozen_thread).await;
    w.advance(366 * 86400);
    let cx = wrapt_core::Ctx::system("purge-test", w.clock.clone());
    let cutoff = cutoff_days(&w, 365);
    assert_eq!(
        w.svc
            .purge_recordings(&cx, cutoff, &[frozen_thread])
            .await
            .unwrap(),
        1
    );
    assert!(w.store.get(&final_key(&free)).is_none());
    assert!(
        w.store.get(&final_key(&frozen)).is_some(),
        "the held thread keeps its recording"
    );
    assert_eq!(chunks(&w).await, 1);
    // released: it goes
    assert_eq!(w.svc.purge_recordings(&cx, cutoff, &[]).await.unwrap(), 1);
    assert_eq!(chunks(&w).await, 0);
}

#[tokio::test]
async fn purge_thread_recordings_deletes_objects_staging_keys_and_rows_of_those_threads_only() {
    use wrapt_console_api::{ConsoleError, ConsoleService as _};
    let w = World::new().await;
    w.tunnel().await;
    let doomed = completed(&w).await;
    // a pending chunk: registered and uploaded to staging, never completed
    let pending = w.registration();
    let staging = w
        .svc
        .register_chunk(&w.gateway(), pending.clone())
        .await
        .unwrap()
        .staging_key
        .unwrap();
    w.store.put(&staging, b"hello".to_vec());
    let other = completed(&w).await;
    let other_thread = uuid::Uuid::from_u128(303);
    move_to_thread(&w, &other, other_thread).await;
    let cx = wrapt_core::Ctx::system("threads", w.clock.clone());

    let n = w.svc.purge_thread_recordings(&cx, &[THREAD]).await.unwrap();
    assert_eq!(n, 2, "the completed and the pending chunk");
    assert!(w.store.get(&final_key(&doomed)).is_none());
    assert!(
        w.store.get(&staging).is_none(),
        "the staging key is deleted too"
    );
    assert!(w.store.get(&final_key(&other)).is_some());
    assert_eq!(chunks(&w).await, 1);
    let bindings: i64 = sqlx::query_scalar("SELECT count(*) FROM console.recording_binding")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(bindings, 3, "bindings stay as tombstones");
    // idempotent, and an empty list is a no-op
    assert_eq!(
        w.svc.purge_thread_recordings(&cx, &[THREAD]).await.unwrap(),
        0
    );
    assert_eq!(w.svc.purge_thread_recordings(&cx, &[]).await.unwrap(), 0);
    // system only
    let member = wrapt_testkit::user_ctx(w.clock.clone());
    assert_eq!(
        w.svc
            .purge_thread_recordings(&member, &[other_thread])
            .await,
        Err(ConsoleError::Forbidden)
    );
    assert_eq!(
        w.svc.purge_thread_recordings(&member, &[]).await,
        Err(ConsoleError::Forbidden)
    );
    assert_eq!(chunks(&w).await, 1);
}

// ---- Claims instead of held transactions (plan db-external-calls-rest, D3) ----

fn system(w: &World) -> wrapt_core::Ctx {
    wrapt_core::Ctx::system("threads", w.clock.clone())
}

#[tokio::test]
async fn r1_no_transaction_is_open_during_the_copy() {
    let w = World::new().await;
    w.tunnel().await;
    let (req, staging) = w.staged().await;
    let (svc, store) = w.gated(timing());
    store.copy.arm();
    let gate = w.gateway();
    let run = tokio::spawn({
        let (svc, staging, id) = (svc.clone(), staging.clone(), req.recording_id);
        async move { svc.complete_chunk(&gate, id, 0, &staging).await }
    });
    store.copy.entered().await;
    assert!(
        w.row_unlocked(req.recording_id).await,
        "the chunk row is not locked during the copy"
    );
    assert_eq!(w.idle_in_transaction().await, 0);
    assert_eq!(
        w.claim_of(req.recording_id).await,
        (true, Some("publish".into()))
    );
    store.copy.release();
    assert_eq!(run.await.unwrap().unwrap().state, RecordingState::Ready);
    assert_eq!(w.claim_of(req.recording_id).await, (false, None));
    assert_eq!(w.store.get(&final_key(&req)).unwrap(), b"hello");
}

#[tokio::test]
async fn r2_a_crashed_completion_is_recovered_by_a_retry() {
    let w = World::new().await;
    w.tunnel().await;
    let (req, staging) = w.staged().await;
    let (svc, store) = w.gated(timing());
    store.copy.arm();
    let gate = w.gateway();
    let first = tokio::spawn({
        let (svc, staging, id) = (svc.clone(), staging.clone(), req.recording_id);
        let gate = gate.clone();
        async move { svc.complete_chunk(&gate, id, 0, &staging).await }
    });
    store.copy.entered().await;
    first.abort();
    w.expire_claim(req.recording_id, 5).await;
    let reply = svc
        .complete_chunk(&gate, req.recording_id, 0, &staging)
        .await
        .unwrap();
    assert_eq!(reply.state, RecordingState::Ready);
    assert_eq!(w.store.get(&final_key(&req)).unwrap(), b"hello");
    store.copy.release();
    assert_eq!(w.claim_of(req.recording_id).await, (false, None));
}

#[tokio::test]
async fn r3_a_second_completion_waits_for_the_claim_then_answers_ready_or_503() {
    let w = World::new().await;
    w.tunnel().await;
    let (req, staging) = w.staged().await;
    let (svc, store) = w.gated(timing());
    store.copy.arm();
    let gate = w.gateway();
    let spawn = |svc: ConsoleService| {
        let (gate, staging, id) = (gate.clone(), staging.clone(), req.recording_id);
        tokio::spawn(async move { svc.complete_chunk(&gate, id, 0, &staging).await })
    };
    let first = spawn(svc.clone());
    store.copy.entered().await;
    let second = spawn(svc.clone());
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert!(!second.is_finished(), "the second caller waits");
    store.copy.release();
    assert_eq!(first.await.unwrap().unwrap().state, RecordingState::Ready);
    assert_eq!(second.await.unwrap().unwrap().state, RecordingState::Ready);
    assert_eq!(w.store.copies(), 1);

    // The first holder stuck past WAIT: the second answers 503.
    let (req, staging) = w.staged().await;
    let mut short = timing();
    short.wait = std::time::Duration::from_millis(500);
    let (svc, store) = w.gated(short);
    store.copy.arm();
    let first = tokio::spawn({
        let (svc, gate, staging, id) =
            (svc.clone(), gate.clone(), staging.clone(), req.recording_id);
        async move { svc.complete_chunk(&gate, id, 0, &staging).await }
    });
    store.copy.entered().await;
    let err = svc
        .complete_chunk(&gate, req.recording_id, 0, &staging)
        .await
        .unwrap_err();
    assert_eq!((err.status(), err.code()), (503, "storage_unavailable"));
    store.copy.release();
    assert_eq!(first.await.unwrap().unwrap().state, RecordingState::Ready);
}

#[tokio::test]
async fn r4_erasure_during_a_publish_fails_and_deletes_nothing() {
    let w = World::new().await;
    w.tunnel().await;
    let (req, staging) = w.staged().await;
    let (svc, store) = w.gated(timing());
    store.copy.arm();
    let gate = w.gateway();
    let run = tokio::spawn({
        let (svc, staging, id) = (svc.clone(), staging.clone(), req.recording_id);
        async move { svc.complete_chunk(&gate, id, 0, &staging).await }
    });
    store.copy.entered().await;
    let err = svc
        .purge_recordings_of(&system(&w), &[THREAD])
        .await
        .unwrap_err();
    assert_eq!((err.status(), err.code()), (503, "storage_unavailable"));
    assert_eq!(chunks(&w).await, 1);
    assert!(w.store.get(&staging).is_some());
    store.copy.release();
    assert_eq!(run.await.unwrap().unwrap().state, RecordingState::Ready);
    assert_eq!(
        svc.purge_recordings_of(&system(&w), &[THREAD])
            .await
            .unwrap(),
        1
    );
    assert_eq!(chunks(&w).await, 0);
    assert!(w.store.get(&final_key(&req)).is_none());
    assert!(w.store.get(&staging).is_none());
}

#[tokio::test]
async fn r5_a_late_copy_after_a_lost_lease_is_cleaned_by_the_purge_after_quarantine() {
    let w = World::new().await;
    w.tunnel().await;
    let (req, staging) = w.staged().await;
    let (svc, store) = w.gated(timing());
    store.copy.arm();
    let gate = w.gateway();
    let run = tokio::spawn({
        let (svc, staging, id) = (svc.clone(), staging.clone(), req.recording_id);
        async move { svc.complete_chunk(&gate, id, 0, &staging).await }
    });
    store.copy.entered().await;
    w.expire_claim(req.recording_id, 0).await;
    // Let the renewal notice the lost lease, then let the late copy land.
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    store.copy.release();
    assert!(
        run.await.unwrap().is_err(),
        "the holder stops without completing"
    );
    assert_eq!(
        w.store.get(&final_key(&req)).unwrap(),
        b"hello",
        "the late copy landed"
    );
    // Within QUARANTINE: the purge refuses and keeps the row.
    let err = svc
        .purge_recordings_of(&system(&w), &[THREAD])
        .await
        .unwrap_err();
    assert_eq!(err.status(), 503);
    assert_eq!(chunks(&w).await, 1);
    assert!(w.store.get(&final_key(&req)).is_some());
    // After QUARANTINE: it deletes both objects and the row, and only then succeeds.
    w.expire_claim(req.recording_id, 16 * 60).await;
    assert_eq!(
        svc.purge_recordings_of(&system(&w), &[THREAD])
            .await
            .unwrap(),
        1
    );
    assert_eq!(chunks(&w).await, 0);
    assert!(w.store.get(&final_key(&req)).is_none());
    assert!(w.store.get(&staging).is_none());
}

#[tokio::test]
async fn r6_purge_deletes_run_with_no_transaction_and_a_failed_delete_keeps_the_row() {
    let w = World::new().await;
    w.tunnel().await;
    let req = completed(&w).await;
    let (svc, store) = w.gated(timing());
    store.delete.arm();
    let run = tokio::spawn({
        let (svc, cx) = (svc.clone(), system(&w));
        async move { svc.purge_recordings_of(&cx, &[THREAD]).await }
    });
    store.delete.entered().await;
    assert!(
        w.row_unlocked(req.recording_id).await,
        "the row is not locked during deletes"
    );
    assert_eq!(w.idle_in_transaction().await, 0);
    assert_eq!(
        w.claim_of(req.recording_id).await,
        (true, Some("purge".into()))
    );
    store.delete.release();
    assert_eq!(run.await.unwrap().unwrap(), 1);
    assert_eq!(chunks(&w).await, 0);

    // A failed delete keeps the row and its claim; once the claim expires the next purge finishes.
    let req = completed(&w).await;
    store
        .fail_delete
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(
        svc.purge_recordings_of(&system(&w), &[THREAD])
            .await
            .is_err()
    );
    assert_eq!(chunks(&w).await, 1);
    assert_eq!(
        w.claim_of(req.recording_id).await,
        (true, Some("purge".into()))
    );
    assert!(w.store.get(&final_key(&req)).is_some());
    store
        .fail_delete
        .store(false, std::sync::atomic::Ordering::SeqCst);
    w.expire_claim(req.recording_id, 1).await;
    assert_eq!(
        svc.purge_recordings_of(&system(&w), &[THREAD])
            .await
            .unwrap(),
        1
    );
    assert_eq!(chunks(&w).await, 0);
    assert!(w.store.get(&final_key(&req)).is_none());
}

#[tokio::test]
async fn r7_a_copy_error_keeps_an_expired_publish_claim_so_the_purge_waits_out_the_quarantine() {
    let w = World::new().await;
    w.tunnel().await;
    let (req, staging) = w.staged().await;
    let (svc, store) = w.gated(timing());
    store
        .fail_copy_after_write
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let gate = w.gateway();
    let err = svc
        .complete_chunk(&gate, req.recording_id, 0, &staging)
        .await
        .unwrap_err();
    assert_eq!(err.status(), 503);
    // The copy may have landed: the claim stays, expired, as a publish claim.
    assert_eq!(
        w.claim_of(req.recording_id).await,
        (true, Some("publish".into()))
    );
    assert!(w.claim_expired(req.recording_id).await);
    assert!(w.store.get(&final_key(&req)).is_some());
    // The purge treats it as a recently expired publish claim: 503, nothing deleted.
    let err = svc
        .purge_recordings_of(&system(&w), &[THREAD])
        .await
        .unwrap_err();
    assert_eq!(err.status(), 503);
    assert_eq!(chunks(&w).await, 1);
    assert!(w.store.get(&final_key(&req)).is_some());
    // A retry takes the expired claim over at once.
    let reply = svc
        .complete_chunk(&gate, req.recording_id, 0, &staging)
        .await
        .unwrap();
    assert_eq!(reply.state, RecordingState::Ready);

    // Again, then the quarantine passes: the purge deletes the row and both objects.
    let (req, staging) = w.staged().await;
    store
        .fail_copy_after_write
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(
        svc.complete_chunk(&gate, req.recording_id, 0, &staging)
            .await
            .is_err()
    );
    w.expire_claim(req.recording_id, 16 * 60).await;
    // The first chunk's takeover left a quarantine floor; let it elapse too.
    sqlx::query(
        "UPDATE console.recording SET purge_not_before = clock_timestamp() - interval '1 second' \
         WHERE purge_not_before IS NOT NULL",
    )
    .execute(w.test.admin())
    .await
    .unwrap();
    assert_eq!(
        svc.purge_recordings_of(&system(&w), &[THREAD])
            .await
            .unwrap(),
        2
    );
    assert_eq!(chunks(&w).await, 0);
    assert!(w.store.get(&final_key(&req)).is_none());
    assert!(w.store.get(&staging).is_none());
}

#[tokio::test]
async fn r8_a_retry_that_took_over_an_expired_claim_keeps_the_purge_quarantine() {
    let w = World::new().await;
    w.tunnel().await;
    let (req, staging) = w.staged().await;
    let (svc, store) = w.gated(timing());
    store.copy.arm();
    let gate = w.gateway();
    // Holder 1: its copy is pending at the gate.
    let run = tokio::spawn({
        let (svc, gate, staging, id) =
            (svc.clone(), gate.clone(), staging.clone(), req.recording_id);
        async move { svc.complete_chunk(&gate, id, 0, &staging).await }
    });
    store.copy.entered().await;
    w.expire_claim(req.recording_id, 0).await;
    // Holder 2 (a retry) takes the expired claim over and completes.
    let reply = svc
        .complete_chunk(&gate, req.recording_id, 0, &staging)
        .await
        .unwrap();
    assert_eq!(reply.state, RecordingState::Ready);
    // Holder 1's copy has not landed; the purge must still wait out the quarantine.
    let err = svc
        .purge_recordings_of(&system(&w), &[THREAD])
        .await
        .unwrap_err();
    assert_eq!(err.status(), 503);
    assert_eq!(chunks(&w).await, 1);
    assert!(w.store.get(&final_key(&req)).is_some());
    // Holder 1's copy lands.
    store.copy.release();
    let _ = run.await.unwrap();
    // The quarantine elapses: the purge deletes the row, the final and the staging object.
    sqlx::query(
        "UPDATE console.recording SET purge_not_before = clock_timestamp() - interval '1 second' \
         WHERE recording_id = $1",
    )
    .bind(req.recording_id)
    .execute(w.test.admin())
    .await
    .unwrap();
    assert_eq!(
        svc.purge_recordings_of(&system(&w), &[THREAD])
            .await
            .unwrap(),
        1
    );
    assert_eq!(chunks(&w).await, 0);
    assert!(w.store.get(&final_key(&req)).is_none());
    assert!(w.store.get(&staging).is_none());
}
