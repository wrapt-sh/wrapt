//! Restoring tombstones (plan D10): the ledger outside Postgres survives a restore and
//! the replay records re-apply the erasures the restored database does not know.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{World, builder};
use uuid::Uuid;
use wrapt_privacy::{PrivacyStore as _, StoreBucket, seal};
use wrapt_privacy_api::{IdentifierKind, Phase, PrivacyService, RequestType, RestoreReport};

/// What a restore from an older backup looks like: the privacy tables are empty.
async fn forget_everything(w: &World) {
    for sql in [
        "DELETE FROM privacy.tombstone",
        "DELETE FROM privacy.request_task",
        "DELETE FROM privacy.request",
        "DELETE FROM privacy.subject",
    ] {
        sqlx::query(sql).execute(w.test.admin()).await.unwrap();
    }
}

async fn erased(w: &World) -> Uuid {
    let request = w.verified(RequestType::Erasure).await;
    w.drain().await;
    assert_eq!(w.status(request.id).await, "completed");
    request.id
}

#[tokio::test]
async fn a_restore_reloads_tombstones_and_reapplies_the_erasure_inline() {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let (b, gamma) = b.module("gamma", Phase::Derived);
    let w = b.build().await;
    let original = erased(&w).await;
    let calls = (alpha.erase_calls(), gamma.erase_calls());
    forget_everything(&w).await;
    assert!(
        !w.privacy
            .is_tombstoned(
                &w.system(),
                IdentifierKind::Email,
                "rowan.vale@wrapt.example"
            )
            .await
            .unwrap()
    );

    let report = w.privacy.restore_tombstones().await.unwrap();
    assert_eq!(
        report,
        RestoreReport {
            tombstones_loaded: 1,
            replays_applied: 1,
            replays_skipped: 0,
            ..RestoreReport::default()
        }
    );
    assert!(
        w.privacy
            .is_tombstoned(
                &w.system(),
                IdentifierKind::Email,
                "rowan.vale@wrapt.example"
            )
            .await
            .unwrap()
    );

    // No worker has run: the tasks ran inline, phase 1 before phase 2.
    let (id, source, reapply_of, status, created_by, ledger): (Uuid, String, Option<Uuid>, String, Uuid, bool) =
        sqlx::query_as("SELECT id, source, reapply_of, status, created_by, ledger_written_at IS NOT NULL FROM privacy.request")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(source, "restore");
    assert_eq!(reapply_of, Some(original));
    assert_eq!(status, "completed");
    assert_eq!(created_by, wrapt_core::principal::SYSTEM_USER_ID.as_uuid());
    assert!(ledger);
    assert_eq!(alpha.erase_calls(), calls.0 + 1);
    assert_eq!(gamma.erase_calls(), calls.1 + 1);
    // The handlers got the complete selectors, names included (an external person known by name).
    let seen = alpha.seen_identifiers();
    assert_eq!(seen.last().unwrap().names, vec!["Rowan Vale"]);
    assert_eq!(seen.last().unwrap().handles, vec!["@rowan"]);
    assert_eq!(w.task_status(id, "alpha").await, "done");
    assert_eq!(w.task_status(id, "gamma").await, "done");

    // Draining afterwards changes nothing: the jobs find the tasks done.
    w.drain().await;
    assert_eq!(alpha.erase_calls(), calls.0 + 1);
    assert_eq!(gamma.erase_calls(), calls.1 + 1);
}

#[tokio::test]
async fn a_second_restore_skips_what_the_first_completed() {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    erased(&w).await;
    forget_everything(&w).await;
    w.privacy.restore_tombstones().await.unwrap();
    let calls = alpha.erase_calls();
    let again = w.privacy.restore_tombstones().await.unwrap();
    assert_eq!(again.replays_applied, 0);
    assert_eq!(again.replays_skipped, 1);
    assert_eq!(again.failed, 0);
    assert_eq!(alpha.erase_calls(), calls);
    assert_eq!(w.count("SELECT count(*) FROM privacy.request").await, 1);
}

#[tokio::test]
async fn an_erasure_the_database_shows_as_completed_is_skipped() {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    erased(&w).await;
    let calls = alpha.erase_calls();
    let report = w.privacy.restore_tombstones().await.unwrap();
    assert_eq!(report.tombstones_loaded, 1);
    assert_eq!(report.replays_applied, 0);
    assert_eq!(report.replays_skipped, 1);
    assert_eq!(alpha.erase_calls(), calls);
    assert_eq!(w.count("SELECT count(*) FROM privacy.request").await, 1);
}

#[tokio::test]
async fn a_closed_original_is_skipped_too() {
    let (b, _alpha) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    let id = erased(&w).await;
    w.privacy.close(&w.admin(), id, "Done").await.unwrap();
    let report = w.privacy.restore_tombstones().await.unwrap();
    assert_eq!(report.replays_skipped, 1);
}

#[tokio::test]
async fn a_request_the_backup_knew_only_as_in_progress_is_applied_again() {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    let id = erased(&w).await;
    sqlx::query("UPDATE privacy.request SET status = 'in_progress' WHERE id = $1")
        .bind(id)
        .execute(w.test.admin())
        .await
        .unwrap();
    let calls = alpha.erase_calls();
    let report = w.privacy.restore_tombstones().await.unwrap();
    assert_eq!(report.replays_applied, 1);
    assert_eq!(alpha.erase_calls(), calls + 1);
    assert_eq!(w.count("SELECT count(*) FROM privacy.request").await, 2);
}

#[tokio::test]
async fn a_failing_task_is_counted() {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let (b, gamma) = b.module("gamma", Phase::Derived);
    let w = b.build().await;
    erased(&w).await;
    forget_everything(&w).await;
    alpha.invalid_erase();
    let report = w.privacy.restore_tombstones().await.unwrap();
    assert_eq!(report.replays_applied, 1);
    assert_eq!(report.failed, 1);
    assert!(report.unfinished >= 1, "{report:?}");
    let status: String = sqlx::query_scalar("SELECT status FROM privacy.request")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "failed");
    assert_eq!(
        gamma.erase_calls(),
        1,
        "phase 2 only ran for the original request"
    );
}

#[tokio::test]
async fn a_task_that_waits_is_handed_to_the_workers() {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    erased(&w).await;
    forget_everything(&w).await;
    let until = wrapt_core::time::Timestamp::from_jiff(
        w.now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_hours(1))
            .unwrap(),
    );
    alpha.pending_runs(1, Some(until));
    let report = w.privacy.restore_tombstones().await.unwrap();
    assert_eq!(report.failed, 0);
    let (id, status): (Uuid, String) = sqlx::query_as("SELECT id, status FROM privacy.request")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "in_progress");
    assert_eq!(w.task_status(id, "alpha").await, "waiting");
    assert!(
        w.unique_keys("privacy.handle_request")
            .await
            .contains(&format!("privacy.task:{id}:alpha:0"))
    );
    w.drain().await;
    assert_eq!(w.status(id).await, "completed");
}

#[tokio::test]
async fn bad_objects_are_counted_and_the_rest_is_still_restored() {
    let (b, _alpha) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    erased(&w).await;
    forget_everything(&w).await;
    w.store.clear(StoreBucket::Replay);
    let other = Uuid::now_v7();
    // A replay record sealed under another pepper, a truncated one, and a malformed tombstone.
    let alien = seal::seal(b"another pepper another pepper another", b"{}").unwrap();
    w.store
        .put(
            StoreBucket::Replay,
            &format!("replay/{other}.json"),
            alien,
            "application/octet-stream",
        )
        .await
        .unwrap();
    let bad = Uuid::now_v7();
    w.store
        .put(
            StoreBucket::Replay,
            &format!("replay/{bad}.json"),
            vec![1, 2, 3],
            "application/octet-stream",
        )
        .await
        .unwrap();
    w.store
        .put(
            StoreBucket::Ledger,
            &format!("tombstones/{bad}.json"),
            b"not json".to_vec(),
            "application/json",
        )
        .await
        .unwrap();
    let report = w.privacy.restore_tombstones().await.unwrap();
    assert_eq!(report.tombstones_loaded, 1);
    assert_eq!(report.replays_applied, 0);
    assert_eq!(report.failed, 3);
    assert!(
        w.privacy
            .is_tombstoned(
                &w.system(),
                IdentifierKind::Email,
                "rowan.vale@wrapt.example"
            )
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn a_replay_record_untouched_by_anything_else_is_not_readable_without_the_pepper() {
    let (b, _alpha) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    let id = erased(&w).await;
    let sealed = w
        .store
        .bytes(StoreBucket::Replay, &format!("replay/{id}.json"))
        .unwrap();
    assert!(seal::open(b"not the pepper not the pepper not the pepper", &sealed).is_err());
}

/// A restore whose handler reports a pending cleanup is unfinished until the cleanup is done;
/// the next run completes the request, phase 2 included.
#[tokio::test]
async fn a_restore_with_a_pending_cleanup_is_unfinished_until_a_rerun_completes_it() {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let (b, gamma) = b.module("gamma", Phase::Derived);
    let w = b.build().await;
    erased(&w).await;
    forget_everything(&w).await;
    let until = wrapt_core::time::Timestamp::from_jiff(
        w.now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_hours(1))
            .unwrap(),
    );
    alpha.pending_runs(1, Some(until));
    let gamma_calls = gamma.erase_calls();
    let first = w.privacy.restore_tombstones().await.unwrap();
    assert_eq!(first.failed, 0);
    assert_eq!(first.unfinished, 1, "{first:?}");
    let tasks: Vec<(&str, &str)> = first
        .unfinished_tasks
        .iter()
        .map(|t| (t.module.as_str(), t.status.as_str()))
        .collect();
    assert_eq!(
        tasks,
        [("alpha", "waiting"), ("gamma", "pending")],
        "{first:?}"
    );
    assert!(first.failure_message().is_some());
    assert_eq!(
        gamma.erase_calls(),
        gamma_calls,
        "phase 2 waits for phase 1"
    );

    // The cleanup is done: a handler re-run reports nothing pending.
    let second = w.privacy.restore_tombstones().await.unwrap();
    assert_eq!(second.failed, 0, "{second:?}");
    assert_eq!(second.unfinished, 0, "{second:?}");
    assert!(second.unfinished_tasks.is_empty());
    assert!(second.failure_message().is_none());
    let (id, status): (Uuid, String) = sqlx::query_as("SELECT id, status FROM privacy.request")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "completed");
    assert_eq!(w.task_status(id, "alpha").await, "done");
    assert_eq!(w.task_status(id, "gamma").await, "done");
    assert_eq!(w.count("SELECT count(*) FROM privacy.request").await, 1);
}

/// A task that failed on every inline attempt is retried by the next run, not skipped.
#[tokio::test]
async fn a_second_restore_retries_a_task_the_first_one_failed() {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let (b, gamma) = b.module("gamma", Phase::Derived);
    let w = b.build().await;
    erased(&w).await;
    forget_everything(&w).await;
    alpha.fail_erase(3);
    let gamma_calls = gamma.erase_calls();
    let first = w.privacy.restore_tombstones().await.unwrap();
    assert_eq!(first.failed, 1, "{first:?}");
    assert!(first.unfinished >= 1, "{first:?}");
    assert!(first.failure_message().is_some());
    assert_eq!(gamma.erase_calls(), gamma_calls);

    // The handler is healthy now.
    let second = w.privacy.restore_tombstones().await.unwrap();
    assert_eq!(second.failed, 0, "{second:?}");
    assert_eq!(second.unfinished, 0, "{second:?}");
    let (id, status): (Uuid, String) = sqlx::query_as("SELECT id, status FROM privacy.request")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "completed");
    assert_eq!(w.task_status(id, "alpha").await, "done");
    assert_eq!(w.task_status(id, "gamma").await, "done");
    assert_eq!(gamma.erase_calls(), gamma_calls + 1);
    assert_eq!(w.count("SELECT count(*) FROM privacy.request").await, 1);
}

#[tokio::test]
async fn the_replay_probe_opens_a_record_the_service_wrote_and_fails_on_another_pepper() {
    use wrapt_core::KeyProbe;
    let (b, _alpha) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    assert_eq!(w.privacy.probe_replay().await.unwrap(), KeyProbe::Empty);
    erased(&w).await;
    assert_eq!(w.privacy.probe_replay().await.unwrap(), KeyProbe::Ok);
    // The same record under another pepper: the probe names the store.
    let key = w
        .store
        .list(StoreBucket::Replay, "replay/")
        .await
        .unwrap()
        .remove(0);
    let sealed = seal::seal(b"another-pepper-than-the-service", b"{}").unwrap();
    w.store
        .put(
            StoreBucket::Replay,
            &key,
            sealed,
            "application/octet-stream",
        )
        .await
        .unwrap();
    match w.privacy.probe_replay().await.unwrap() {
        KeyProbe::Failed(reason) => assert!(reason.contains("privacy.replay"), "{reason}"),
        other => panic!("{other:?}"),
    }
}
