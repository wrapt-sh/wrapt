//! `FilesService::purge_owner_prefix`: the files under an owner prefix are purged, a legal hold is
//! reported and not skipped, `remaining` stays above 0 until `files.sweep` deleted the bytes.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use bytes::Bytes;
use futures_util::StreamExt;
use support::service::World;
use support::sweeper::Sweeper;
use support::{Entity, ROOT};
use wrapt_files_api::{FilesError, IngestBody, IngestDraft, PurgeProgress, Purpose};

fn media() -> Vec<u8> {
    let mut v = vec![
        0x00, 0x00, 0x00, 0x18, 0x66, 0x74, 0x79, 0x70, 0x69, 0x73, 0x6f, 0x6d, 0x00, 0x00, 0x02,
        0x00, 0x69, 0x73, 0x6f, 0x6d, 0x69, 0x73, 0x6f, 0x32,
    ];
    v.resize(3000, 7);
    v
}

fn body(data: &[u8]) -> IngestBody {
    futures_util::stream::iter(vec![Ok::<_, std::io::Error>(Bytes::copy_from_slice(data))]).boxed()
}

fn draft(owner: &Entity, version: &str) -> IngestDraft {
    IngestDraft {
        owner: owner.reference.clone(),
        purpose: Purpose::Media,
        artefact: "raw".to_owned(),
        version: version.to_owned(),
        filename: "source.mp4".to_owned(),
        declared_size: None,
        max_bytes: 10 * 1024 * 1024,
        retention_class: None,
    }
}

fn prefix_of(owner: &Entity) -> String {
    format!("tasks/task/{}/", owner.id)
}

#[tokio::test]
async fn remaining_stays_above_zero_until_the_sweep_and_other_owners_are_untouched() {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let (a, b) = (w.task().await, w.task().await);
    let cx = w.system_cx();
    let a1 = w
        .svc
        .ingest(&cx, draft(&a, "g1"), body(&media()))
        .await
        .unwrap();
    let a2 = w
        .svc
        .ingest(&cx, draft(&a, "g2"), body(&media()))
        .await
        .unwrap();
    let b1 = w
        .svc
        .ingest(&cx, draft(&b, "g1"), body(&media()))
        .await
        .unwrap();

    let p = w.svc.purge_owner_prefix(&cx, &prefix_of(&a)).await.unwrap();
    assert_eq!(
        p,
        PurgeProgress {
            remaining: 2,
            held: 0
        }
    );
    assert_eq!(w.get_status(a1.id).await, "deleted");
    assert_eq!(w.get_status(a2.id).await, "deleted");
    assert_eq!(w.get_status(b1.id).await, "ready");
    // Polling again before the sweep: still pending, nothing more queued.
    let again = w.svc.purge_owner_prefix(&cx, &prefix_of(&a)).await.unwrap();
    assert_eq!(
        again,
        PurgeProgress {
            remaining: 2,
            held: 0
        }
    );

    sweeper.run(&w).await;
    let done = w.svc.purge_owner_prefix(&cx, &prefix_of(&a)).await.unwrap();
    assert_eq!(
        done,
        PurgeProgress {
            remaining: 0,
            held: 0
        }
    );
    // The broad prefix finds the other owner's file too.
    let all = w.svc.purge_owner_prefix(&cx, "tasks/task/").await.unwrap();
    assert_eq!(
        all,
        PurgeProgress {
            remaining: 1,
            held: 0
        }
    );
    sweeper.run(&w).await;
    let all = w.svc.purge_owner_prefix(&cx, "tasks/task/").await.unwrap();
    assert_eq!(
        all,
        PurgeProgress {
            remaining: 0,
            held: 0
        }
    );
}

#[tokio::test]
async fn a_legal_hold_is_counted_as_held_and_keeps_the_file() {
    let w = World::memory().await;
    let owner = w.task().await;
    let cx = w.system_cx();
    let held = w
        .svc
        .ingest(&cx, draft(&owner, "g1"), body(&media()))
        .await
        .unwrap();
    let free = w
        .svc
        .ingest(&cx, draft(&owner, "g2"), body(&media()))
        .await
        .unwrap();
    w.svc
        .set_legal_hold(&w.cx(ROOT), held.id, true)
        .await
        .unwrap();

    let p = w
        .svc
        .purge_owner_prefix(&cx, &prefix_of(&owner))
        .await
        .unwrap();
    assert_eq!(
        p,
        PurgeProgress {
            remaining: 1,
            held: 1
        }
    );
    assert_eq!(w.get_status(held.id).await, "ready");
    assert_eq!(w.get_status(free.id).await, "deleted");
}

#[tokio::test]
async fn only_system_callers_and_slash_terminated_prefixes_are_accepted() {
    let w = World::memory().await;
    let owner = w.task().await;
    assert_eq!(
        w.svc
            .purge_owner_prefix(&w.cx(ROOT), &prefix_of(&owner))
            .await
            .unwrap_err(),
        FilesError::Forbidden
    );
    for bad in ["", "tasks", "tasks/task"] {
        let e = w
            .svc
            .purge_owner_prefix(&w.system_cx(), bad)
            .await
            .unwrap_err();
        assert!(matches!(e, FilesError::Invalid(_)), "{bad}: {e:?}");
    }
}

#[tokio::test]
async fn a_pending_browser_upload_has_its_staging_key_and_url_ended_by_the_purge() {
    use support::ALICE;
    use support::service::register;
    let w = World::memory().await;
    let task = w.task().await;
    let single = w
        .svc
        .register_upload(&w.cx(ALICE), register(&task, "a.txt", "text/plain", 5))
        .await
        .unwrap();
    let staging = w.key_of(single.upload_id).await;
    let url_ends = w.url_expires_at(single.upload_id).await;
    let multi = w
        .svc
        .register_upload(
            &w.cx(ALICE),
            register(&task, "big.bin", "application/octet-stream", 2050),
        )
        .await
        .unwrap();
    let multi_key = w.key_of(multi.upload_id).await;
    let multi_id: String =
        sqlx::query_scalar("SELECT multipart_id FROM files.upload WHERE object_id = $1")
            .bind(multi.upload_id)
            .fetch_one(w.pool())
            .await
            .unwrap();

    let cx = w.system_cx();
    w.svc
        .purge_owner_prefix(&cx, &prefix_of(&task))
        .await
        .unwrap();

    // The upload rows are gone, so the tickets cannot be completed.
    let open: i64 = sqlx::query_scalar("SELECT count(*) FROM files.upload")
        .fetch_one(w.pool())
        .await
        .unwrap();
    assert_eq!(open, 0);
    let late = w
        .svc
        .complete_upload(&w.cx(ALICE), single.upload_id, Vec::new())
        .await;
    assert!(late.is_err());
    // The staging key stays in the ledger until the issued URL and the settle time are over; the
    // multipart key carries its upload id.
    let ledger = w.ledger().await;
    let s = ledger
        .iter()
        .find(|l| l.key == staging)
        .expect("staging ledgered");
    assert!(s.not_before >= url_ends);
    let m = ledger
        .iter()
        .find(|l| l.key == multi_key)
        .expect("multipart ledgered");
    assert_eq!(m.multipart_id.as_deref(), Some(multi_id.as_str()));
}

#[tokio::test]
async fn a_young_completion_attempt_keeps_the_purge_pending_until_its_copy_is_swept() {
    use support::ALICE;
    use support::service::register;
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let task = w.task().await;
    let single = w
        .svc
        .register_upload(&w.cx(ALICE), register(&task, "a.txt", "text/plain", 5))
        .await
        .unwrap();
    let url_ends = w.url_expires_at(single.upload_id).await;
    let settle = i64::try_from(w.config.settle_s).unwrap();
    // A completion starts shortly before the staging URL and the settle time are over and crashes
    // after it copied the bytes: its attempt row is young when the staging key is swept.
    let to_ledger_due = (url_ends.as_jiff() + jiff::SignedDuration::from_secs(settle))
        .duration_since(w.now().as_jiff())
        .as_secs();
    w.advance(to_ledger_due - 10);
    let copy = format!("{}attempt-copy", prefix_of(&task));
    sqlx::query(
        "INSERT INTO files.attempt (id, object_id, bucket, key, started_at) \
         VALUES (gen_random_uuid(), $1, $2, $3, $4)",
    )
    .bind(single.upload_id)
    .bind(&w.bucket)
    .bind(&copy)
    .bind(w.now())
    .execute(w.pool())
    .await
    .unwrap();
    w.memory_store().put_object(&w.bucket, &copy, vec![1, 2, 3]);

    let cx = w.system_cx();
    w.svc
        .purge_owner_prefix(&cx, &prefix_of(&task))
        .await
        .unwrap();
    // The staging key falls due; the attempt is younger than the settle time.
    w.advance(11);
    sweeper.run(&w).await;
    let progress = w
        .svc
        .purge_owner_prefix(&cx, &prefix_of(&task))
        .await
        .unwrap();
    assert!(
        progress.remaining > 0,
        "the purge reports done while a completion copy is still in the store"
    );
    assert!(w.exists(&copy).await);
    // Once the settle time is over the sweep deletes the copy and the purge is done.
    w.advance(settle + 1);
    sweeper.run(&w).await;
    sweeper.run(&w).await;
    assert!(!w.exists(&copy).await);
    let done = w
        .svc
        .purge_owner_prefix(&cx, &prefix_of(&task))
        .await
        .unwrap();
    assert_eq!(done.remaining, 0);
}

#[tokio::test]
async fn a_multipart_upload_created_after_a_purge_removed_its_row_is_aborted() {
    use std::sync::Arc;
    use support::ALICE;
    use support::service::register;
    use tokio::sync::Notify;
    use wrapt_files::testing::HookPoint;
    let w = World::memory().await;
    let task = w.task().await;
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    w.memory_store().on(HookPoint::CreateMultipartAfter, {
        let (entered, release) = (entered.clone(), release.clone());
        move |_, _| {
            let (entered, release) = (entered.clone(), release.clone());
            Box::pin(async move {
                entered.notify_one();
                release.notified().await;
            })
        }
    });
    // The registration commits its row and then waits for the store to create the upload.
    let registration = {
        let (svc, cx, req) = (
            w.svc.clone(),
            w.cx(ALICE),
            register(&task, "big.bin", "application/octet-stream", 2050),
        );
        tokio::spawn(async move { svc.register_upload(&cx, req).await })
    };
    entered.notified().await;
    // The purge runs in between: the upload row has no multipart id yet.
    w.svc
        .purge_owner_prefix(&w.system_cx(), &prefix_of(&task))
        .await
        .unwrap();
    release.notify_one();
    let outcome = registration.await.unwrap();
    assert!(
        outcome.is_err(),
        "the registration returned part URLs for a purged upload"
    );
    assert_eq!(
        w.memory_store().open_uploads(),
        0,
        "the multipart upload created after the purge stays open"
    );
}
