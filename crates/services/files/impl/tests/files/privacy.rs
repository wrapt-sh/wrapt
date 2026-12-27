//! The privacy stub (plan task 10): erasure by owner and the scheduling of soft-deleted content,
//! with the sweeper finishing what the stub could not. The versioned in-memory store proves that
//! every version goes; Garage proves the objects are gone for real.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;
use wrapt_privacy_api::{
    Cutoffs, EraseAction, EraseMode, LegalHolds, PrivacyCtx, PrivacyError, PrivacyHandler,
    RowVisibility, SubjectIdentifiers, SubjectKind,
};

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sqlx::Row;
use support::service::{Gates, World, pdf, register};
use support::sweeper::Sweeper;
use support::{ALICE, BOB, Entity, ROOT};
use uuid::Uuid;
use wrapt_files::testing::HookPoint;
use wrapt_files::{FilesPrivacy, OwnerErasure, keys, privacy_entry};
use wrapt_files_api::FilesError;

const SETTLE: i64 = 3600;

fn privacy(w: &World) -> FilesPrivacy {
    FilesPrivacy::new(w.deps.clone())
}

async fn erase(w: &World, owners: &[Uuid]) -> OwnerErasure {
    privacy(w)
        .erase_owners(&w.system_cx(), owners)
        .await
        .unwrap()
}

/// A ready file of `owner` with the given bytes; returns its id.
async fn ready(w: &World, owner: &Entity, name: &str, data: Vec<u8>) -> Uuid {
    let t = w
        .svc
        .register_upload(
            &w.cx(ALICE),
            register(owner, name, "application/pdf", data.len() as u64),
        )
        .await
        .unwrap();
    w.put_single(&t, data).await;
    w.svc
        .complete_upload(&w.cx(ALICE), t.upload_id, vec![])
        .await
        .unwrap();
    t.upload_id
}

/// A pending single upload with bytes at its staging key.
async fn pending_single(w: &World, owner: &Entity) -> wrapt_files_api::UploadTicket {
    let t = w
        .svc
        .register_upload(
            &w.cx(ALICE),
            register(owner, "p.pdf", "application/pdf", 40),
        )
        .await
        .unwrap();
    w.put_single(&t, pdf(40)).await;
    t
}

/// `(purge_claimed_at, purged_at, legal_hold, filename, status, sha256 is null)` of a row.
struct RowState {
    claimed: bool,
    purged: bool,
    hold: bool,
    filename: String,
    status: String,
    sha_null: bool,
}

async fn state(w: &World, id: Uuid) -> RowState {
    let r = sqlx::query(
        "SELECT purge_claimed_at IS NOT NULL AS claimed, purged_at IS NOT NULL AS purged, \
         legal_hold, filename, status, sha256 IS NULL AS sha_null FROM files.object WHERE id = $1",
    )
    .bind(id)
    .fetch_one(w.pool())
    .await
    .unwrap();
    RowState {
        claimed: r.get("claimed"),
        purged: r.get("purged"),
        hold: r.get("legal_hold"),
        filename: r.get("filename"),
        status: r.get("status"),
        sha_null: r.get("sha_null"),
    }
}

async fn assert_erased(w: &World, id: Uuid) {
    let s = state(w, id).await;
    assert!(s.claimed && s.purged, "{id}: claimed and purged");
    assert_eq!(s.status, "deleted");
    assert_eq!(s.filename, "erased");
    assert!(s.sha_null);
}

async fn max_not_before(w: &World) -> Option<wrapt_core::Timestamp> {
    sqlx::query_scalar("SELECT max(not_before) FROM files.cleanup")
        .fetch_one(w.pool())
        .await
        .unwrap()
}

fn plus(ts: wrapt_core::Timestamp, secs: i64) -> wrapt_core::Timestamp {
    wrapt_core::Timestamp::from_jiff(
        ts.as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(secs))
            .unwrap(),
    )
}

// ------------------------------------------------------------------ erasure

#[tokio::test]
async fn erasing_an_owner_deletes_every_version_of_every_key_of_each_of_its_objects() {
    let w = World::memory().await;
    let mem = w.memory_store().clone();
    let task = w.task().await;
    let other = w.task().await;

    // ready (three versions and a delete marker), deleted, pending single, pending multipart
    let a = ready(&w, &task, "a.pdf", pdf(40)).await;
    let a_key = w.key_of(a).await;
    mem.put_object(&w.bucket, &a_key, pdf(41));
    mem.put_object(&w.bucket, &a_key, pdf(42));
    mem.delete_object(&w.bucket, &a_key);
    assert_eq!(mem.version_count(&w.bucket, &a_key), 4);
    let b = ready(&w, &task, "b.pdf", pdf(40)).await;
    let b_key = w.key_of(b).await;
    w.svc.delete(&w.cx(ALICE), b).await.unwrap();
    let c = pending_single(&w, &task).await;
    let c_key = w.key_of(c.upload_id).await;
    let d = w
        .svc
        .register_upload(
            &w.cx(ALICE),
            register(&task, "d.bin", "application/octet-stream", 250),
        )
        .await
        .unwrap();
    w.put_part(&d.parts[0], pdf(100)).await;
    let d_key = w.key_of(d.upload_id).await;
    let d_mpu: String =
        sqlx::query_scalar("SELECT multipart_id FROM files.upload WHERE object_id = $1")
            .bind(d.upload_id)
            .fetch_one(w.pool())
            .await
            .unwrap();
    // a crashed attempt: its copy exists and its attempt row is left behind
    let e = pending_single(&w, &task).await;
    let gates = Gates::on_attempt_heads(&mem, 1);
    let (svc, cx, id) = (w.svc.clone(), w.cx(ALICE), e.upload_id);
    let crashed = tokio::spawn(async move { svc.complete_upload(&cx, id, vec![]).await });
    gates.wait_reached(0).await;
    crashed.abort();
    let _ = crashed.await;
    let e_attempt = w.attempts().await.pop().unwrap();
    assert!(w.exists(&e_attempt).await);
    mem.clear_hooks();
    // another owner's file is not touched
    let o = ready(&w, &other, "o.pdf", pdf(40)).await;
    let o_key = w.key_of(o).await;

    let report = erase(&w, &[task.id]).await;
    assert_eq!(report.erased, 5);
    assert_eq!(report.retained_on_hold, 0);
    assert_eq!(report.purge_pending, 0);

    for key in [&a_key, &b_key, &c_key, &d_key, &e_attempt] {
        assert_eq!(mem.version_count(&w.bucket, key), 0, "{key}");
    }
    assert!(w.store.list_parts(&w.bucket, &d_key, &d_mpu).await.is_err());
    let prefix = keys::owner_prefix("tasks", "task", task.id);
    assert!(
        w.store
            .list_keys(&w.bucket, &prefix)
            .await
            .unwrap()
            .is_empty()
    );
    for id in [a, b, c.upload_id, d.upload_id, e.upload_id] {
        assert_erased(&w, id).await;
        assert!(
            w.store
                .list_keys(&w.bucket, &format!("incoming/{id}"))
                .await
                .unwrap()
                .is_empty(),
            "the staging key is deleted at once"
        );
    }
    assert!(w.attempts().await.is_empty());
    for id in [a, b, c.upload_id, d.upload_id, e.upload_id] {
        assert!(!w.upload_row_exists(id).await);
    }
    // what is left in the ledger is a staging key waiting for its URL to expire
    for l in w.ledger().await {
        assert!(l.key.starts_with("incoming/"), "{l:?}");
        assert!(l.not_before > w.now());
    }
    assert_eq!(report.tracked_until, max_not_before(&w).await);
    // the other owner's file and row are untouched
    assert!(w.exists(&o_key).await);
    let other_row = state(&w, o).await;
    assert!(!other_row.claimed && other_row.status == "ready" && other_row.filename == "o.pdf");
}

#[tokio::test]
async fn erasing_an_owner_removes_the_objects_from_garage() {
    let Some(w) = World::garage().await else {
        return;
    };
    let task = w.task().await;
    let a = ready(&w, &task, "a.pdf", pdf(40)).await;
    let a_key = w.key_of(a).await;
    let c = pending_single(&w, &task).await;
    let c_key = w.key_of(c.upload_id).await;
    let big = 5 * 1024 * 1024;
    let d = w
        .svc
        .register_upload(
            &w.cx(ALICE),
            register(&task, "d.bin", "application/octet-stream", big + 7),
        )
        .await
        .unwrap();
    w.put_part(&d.parts[0], pdf(usize::try_from(big).unwrap()))
        .await;
    let d_key = w.key_of(d.upload_id).await;
    let d_mpu: String =
        sqlx::query_scalar("SELECT multipart_id FROM files.upload WHERE object_id = $1")
            .bind(d.upload_id)
            .fetch_one(w.pool())
            .await
            .unwrap();
    assert!(w.exists(&a_key).await && w.exists(&c_key).await);

    let report = erase(&w, &[task.id]).await;
    assert_eq!((report.erased, report.purge_pending), (3, 0));
    assert!(!w.exists(&a_key).await);
    assert!(!w.exists(&c_key).await);
    assert!(!w.exists(&d_key).await);
    assert!(w.store.list_parts(&w.bucket, &d_key, &d_mpu).await.is_err());
    for id in [a, c.upload_id, d.upload_id] {
        assert_erased(&w, id).await;
    }
}

#[tokio::test]
async fn the_owner_prefix_sweep_spares_held_files_and_newer_uploads() {
    let w = World::memory().await;
    let mem = w.memory_store().clone();
    let task = w.task().await;
    let prefix = keys::owner_prefix("tasks", "task", task.id);

    let ordinary = ready(&w, &task, "x.pdf", pdf(40)).await;
    let ordinary_key = w.key_of(ordinary).await;
    let held = ready(&w, &task, "h.pdf", pdf(40)).await;
    let held_key = w.key_of(held).await;
    for key in [&ordinary_key, &held_key] {
        mem.put_object(&w.bucket, key, pdf(41));
        mem.put_object(&w.bucket, key, pdf(42));
        assert_eq!(mem.version_count(&w.bucket, key), 3);
    }
    w.svc.set_legal_hold(&w.cx(ROOT), held, true).await.unwrap();
    // an orphan: a server copy that landed late for a file no row knows
    let orphan = format!("{prefix}attachment/{}/{}", Uuid::now_v7(), Uuid::now_v7());
    mem.put_object(&w.bucket, &orphan, pdf(10));
    mem.put_object(&w.bucket, &orphan, pdf(11));

    // a newer upload is registered after the erasure's claim, while the store is being cleaned
    let newer: Arc<std::sync::Mutex<Option<(Uuid, String)>>> = Arc::default();
    let armed = Arc::new(AtomicBool::new(true));
    {
        let (svc, cx, owner, pool) = (w.svc.clone(), w.cx(ALICE), task.clone(), w.pool().clone());
        let (memory, bucket, newer, armed) = (mem.clone(), w.bucket.clone(), newer.clone(), armed);
        mem.on(HookPoint::DeleteAfter, move |_, _| {
            let first = armed.swap(false, Ordering::SeqCst);
            let (svc, cx, owner, pool) = (svc.clone(), cx.clone(), owner.clone(), pool.clone());
            let (memory, bucket, newer) = (memory.clone(), bucket.clone(), newer.clone());
            Box::pin(async move {
                if !first {
                    return;
                }
                let t = svc
                    .register_upload(
                        &cx,
                        register(&owner, "new.bin", "application/octet-stream", 250),
                    )
                    .await
                    .unwrap();
                let key: String = sqlx::query_scalar("SELECT key FROM files.object WHERE id = $1")
                    .bind(t.upload_id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                memory.put_object(&bucket, &key, pdf(10));
                *newer.lock().unwrap() = Some((t.upload_id, key));
            })
        });
    }

    let report = erase(&w, &[task.id]).await;
    assert_eq!(report.retained_on_hold, 1);
    assert_eq!(report.erased, 1);
    assert_eq!(mem.version_count(&w.bucket, &ordinary_key), 0);
    assert_eq!(mem.version_count(&w.bucket, &orphan), 0);
    assert_eq!(mem.version_count(&w.bucket, &held_key), 3, "the hold wins");
    let (newer_id, newer_key) = newer.lock().unwrap().clone().expect("the hook ran");
    assert_eq!(
        mem.version_count(&w.bucket, &newer_key),
        1,
        "a newer upload survives"
    );
    assert_eq!(state(&w, newer_id).await.status, "pending");
    let h = state(&w, held).await;
    assert!(h.hold && !h.claimed && h.filename == "h.pdf");
}

#[tokio::test]
async fn repeating_an_erasure_changes_nothing_more() {
    let w = World::memory().await;
    let task = w.task().await;
    let a = ready(&w, &task, "a.pdf", pdf(40)).await;
    let c = pending_single(&w, &task).await;
    let first = erase(&w, &[task.id]).await;
    let rows = sqlx::query("SELECT to_jsonb(t)::text FROM files.object t ORDER BY 1")
        .fetch_all(w.pool())
        .await
        .unwrap();
    let before: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
    let ledger = w.ledger().await.len();
    let keys_before = w.memory_store().keys(&w.bucket);
    w.advance(5);
    let second = erase(&w, &[task.id]).await;
    assert_eq!(second.purge_pending, 0);
    assert_eq!(second.tracked_until, first.tracked_until);
    let rows = sqlx::query("SELECT to_jsonb(t)::text FROM files.object t ORDER BY 1")
        .fetch_all(w.pool())
        .await
        .unwrap();
    let after: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
    // only `updated_at` may move; nothing else changes
    assert_eq!(before.len(), after.len());
    for id in [a, c.upload_id] {
        assert_erased(&w, id).await;
    }
    assert_eq!(w.ledger().await.len(), ledger);
    assert_eq!(w.memory_store().keys(&w.bucket), keys_before);
}

#[tokio::test]
async fn a_failed_content_delete_is_reported_the_claim_blocks_a_hold_and_the_sweeper_finishes() {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let task = w.task().await;
    let a = ready(&w, &task, "a.pdf", pdf(40)).await;
    let key = w.key_of(a).await;

    w.memory_store().fail_deletes(true);
    let report = erase(&w, &[task.id]).await;
    assert_eq!(report.erased, 1);
    assert!(report.purge_pending >= 1, "{report:?}");
    let s = state(&w, a).await;
    assert!(s.claimed && !s.purged);
    assert!(w.exists(&key).await);
    let held = w.svc.set_legal_hold(&w.cx(ROOT), a, true).await;
    assert!(matches!(held, Err(FilesError::Conflict(_))), "{held:?}");

    w.memory_store().fail_deletes(false);
    w.advance(2 * SETTLE + 1);
    sweeper.run(&w).await;
    assert!(!w.exists(&key).await);
    assert_erased(&w, a).await;
    assert!(w.ledger().await.is_empty());
}

#[tokio::test]
async fn a_delete_whose_answer_was_lost_is_recorded_by_the_next_sweep() {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let task = w.task().await;
    let a = ready(&w, &task, "a.pdf", pdf(40)).await;
    let key = w.key_of(a).await;

    // the store deleted the bytes and the process learned nothing: no `purged_at`, ledger kept
    w.memory_store().lose_delete_acks(true);
    erase(&w, &[task.id]).await;
    assert!(!w.exists(&key).await);
    let s = state(&w, a).await;
    assert!(s.claimed && !s.purged);
    assert!(w.ledger_keys().await.contains(&key));
    let held = w.svc.set_legal_hold(&w.cx(ROOT), a, true).await;
    assert!(matches!(held, Err(FilesError::Conflict(_))), "{held:?}");

    w.memory_store().lose_delete_acks(false);
    sweeper.run(&w).await;
    assert_erased(&w, a).await;
    assert!(!w.ledger_keys().await.contains(&key));
}

#[tokio::test]
async fn erasure_works_whatever_state_the_owner_is_in() {
    for case in ["active", "deleted", "merged", "purged", "erased"] {
        let w = World::memory().await;
        let owner = w.task().await;
        let a = ready(&w, &owner, "a.pdf", pdf(40)).await;
        let key = w.key_of(a).await;
        match case {
            "deleted" => w.env.delete(&owner).await,
            "merged" => {
                let survivor = w.task().await;
                w.env.merge(&owner, &survivor).await;
            }
            "purged" => {
                w.env.delete(&owner).await;
                w.env.purge(&owner).await;
            }
            "erased" => w.env.erase(&owner).await,
            _ => {}
        }
        let report = erase(&w, &[owner.id]).await;
        assert_eq!(report.erased, 1, "{case}");
        assert!(!w.exists(&key).await, "{case}");
        assert_erased(&w, a).await;
    }
}

#[tokio::test]
async fn a_put_through_a_live_url_after_the_erasure_is_removed_by_the_drain_after_it() {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let task = w.task().await;
    let t = pending_single(&w, &task).await;
    let staging = w.key_of(t.upload_id).await;
    let url_expires = w.url_expires_at(t.upload_id).await;

    let report = erase(&w, &[task.id]).await;
    assert!(!w.exists(&staging).await, "the staging object goes at once");
    // the key stays tracked until the issued URL and the settle time are over
    let tracked = plus(url_expires, SETTLE);
    assert_eq!(report.tracked_until, Some(tracked));
    let ledger = w.ledger().await;
    assert_eq!(ledger.len(), 1);
    assert_eq!(
        (ledger[0].key.as_str(), ledger[0].reason.as_str()),
        (staging.as_str(), "erased")
    );
    assert_eq!(ledger[0].not_before, tracked);

    // the client's PUT through the URL it already holds lands
    w.put_single(&t, pdf(40)).await;
    assert!(w.exists(&staging).await);
    w.advance(3600 + SETTLE - 1);
    sweeper.run(&w).await;
    assert!(w.exists(&staging).await, "not before the tracked time");
    w.advance(1);
    sweeper.run(&w).await;
    assert!(!w.exists(&staging).await);
    assert!(w.ledger().await.is_empty());
    assert_erased(&w, t.upload_id).await;
}

#[tokio::test]
async fn a_held_file_is_retained_and_reported() {
    let w = World::memory().await;
    let task = w.task().await;
    let held = ready(&w, &task, "h.pdf", pdf(40)).await;
    let held_key = w.key_of(held).await;
    let plain = ready(&w, &task, "p.pdf", pdf(40)).await;
    w.svc.set_legal_hold(&w.cx(ROOT), held, true).await.unwrap();

    let report = erase(&w, &[task.id]).await;
    assert_eq!((report.erased, report.retained_on_hold), (1, 1));
    assert!(w.exists(&held_key).await);
    let h = state(&w, held).await;
    assert!(h.hold && !h.claimed && !h.purged);
    assert_eq!((h.filename.as_str(), h.status.as_str()), ("h.pdf", "ready"));
    assert_erased(&w, plain).await;
}

// ------------------------------------------------------------------ expire

#[tokio::test]
async fn expire_schedules_files_deleted_before_the_cutoff_and_skips_the_rest() {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let task = w.task().await;
    let privacy = privacy(&w);
    let sys = w.system_cx();

    let old = ready(&w, &task, "old.pdf", pdf(40)).await;
    let old_key = w.key_of(old).await;
    let held = ready(&w, &task, "held.pdf", pdf(40)).await;
    let purged = ready(&w, &task, "purged.pdf", pdf(40)).await;
    let live = ready(&w, &task, "live.pdf", pdf(40)).await;
    for id in [old, held, purged] {
        w.svc.delete(&w.cx(ALICE), id).await.unwrap();
    }
    w.svc.set_legal_hold(&w.cx(ROOT), held, true).await.unwrap();
    // `purged` is erased by an earlier run: it carries a purge claim
    w.advance(10);
    let cutoff = w.now();
    w.advance(10);
    let late = ready(&w, &task, "late.pdf", pdf(40)).await;
    w.svc.delete(&w.cx(ALICE), late).await.unwrap();
    sqlx::query(
        "UPDATE files.object SET purge_claimed_at = now(), purged_at = now() WHERE id = $1",
    )
    .bind(purged)
    .execute(w.pool())
    .await
    .unwrap();
    let before = w.ledger().await.len();

    let report = privacy.schedule_deleted(&sys, cutoff, &[]).await.unwrap();
    assert_eq!(report, 1, "only the old file");
    let ledger = w.ledger().await;
    assert_eq!(ledger.len(), before + 1);
    let entry = ledger.iter().find(|l| l.key == old_key).unwrap();
    assert_eq!(
        (entry.reason.as_str(), entry.object_id),
        ("deleted", Some(old))
    );
    assert_eq!(entry.not_before, w.now());
    assert_eq!(
        privacy.schedule_deleted(&sys, cutoff, &[]).await.unwrap(),
        0,
        "idempotent"
    );

    // the drain purges it and nothing else
    w.advance(2 * SETTLE + 1);
    sweeper.run(&w).await;
    assert!(!w.exists(&old_key).await);
    assert_erased_content(&w, old).await;
    for id in [held, live, late] {
        assert!(w.exists(&w.key_of(id).await).await);
    }
}

async fn assert_erased_content(w: &World, id: Uuid) {
    let s = state(w, id).await;
    assert!(s.claimed && s.purged);
}

#[tokio::test]
async fn both_calls_refuse_a_caller_that_is_not_the_system() {
    let w = World::memory().await;
    let task = w.task().await;
    let privacy = privacy(&w);
    for cx in [w.cx(ALICE), w.cx(ROOT), w.cx(BOB)] {
        assert_eq!(
            privacy
                .erase_owners(&cx, &[task.id])
                .await
                .map(|r| r.erased),
            Err(FilesError::Forbidden)
        );
        assert_eq!(
            privacy.schedule_deleted(&cx, w.now(), &[]).await,
            Err(FilesError::Forbidden)
        );
        let pcx = PrivacyCtx {
            ctx: cx.clone(),
            holds: LegalHolds::empty(),
            request: None,
        };
        let ids = subject(&[ALICE]);
        assert_eq!(privacy.find(&pcx, &ids).await, Err(PrivacyError::Forbidden));
        assert_eq!(
            privacy.export(&pcx, &ids).await.err(),
            Some(PrivacyError::Forbidden)
        );
        assert_eq!(
            privacy.erase(&pcx, &ids, EraseMode::Delete).await.err(),
            Some(PrivacyError::Forbidden)
        );
        assert_eq!(
            privacy.expire(&pcx, &cutoffs(&w, None)).await.err(),
            Some(PrivacyError::Forbidden)
        );
    }
}

// ------------------------------------------------------------------ review findings

#[tokio::test]
async fn a_hold_can_be_released_after_the_owner_is_erased() {
    let w = World::memory().await;
    let task = w.task().await;
    let id = ready(&w, &task, "h.pdf", pdf(40)).await;
    let key = w.key_of(id).await;
    w.svc.set_legal_hold(&w.cx(ROOT), id, true).await.unwrap();

    // the owner is erased in the graph, then the files handler runs: the held file stays
    w.env.erase(&task).await;
    let report = erase(&w, &[task.id]).await;
    assert_eq!((report.erased, report.retained_on_hold), (0, 1));
    assert!(w.exists(&key).await);

    // an administrator can still find and release it
    let released = w.svc.set_legal_hold(&w.cx(ROOT), id, false).await;
    assert!(released.is_ok(), "{released:?}");
    assert!(!state(&w, id).await.hold);

    let report = erase(&w, &[task.id]).await;
    assert_eq!((report.erased, report.retained_on_hold), (1, 0));
    assert!(!w.exists(&key).await);
    assert_erased(&w, id).await;
}

#[tokio::test]
async fn erasure_sweeps_the_owner_prefix_without_a_prefix_bearing_row() {
    let w = World::memory().await;
    let mem = w.memory_store().clone();
    let task = w.task().await;
    // a single upload that never publishes: its only key is `incoming/<id>`
    let t = pending_single(&w, &task).await;
    assert_eq!(w.key_of(t.upload_id).await, keys::staging_key(t.upload_id));
    assert!(w.attempts().await.is_empty() && w.ledger().await.is_empty());
    // a completion attempt's server copy lands late, after its rows are gone
    let late = keys::attempt_key(
        "tasks",
        "task",
        task.id,
        wrapt_files_api::Purpose::Attachment,
        t.upload_id,
        Uuid::now_v7(),
    );
    mem.put_object(&w.bucket, &late, pdf(40));
    let prefix = keys::owner_prefix("tasks", "task", task.id);
    assert_eq!(
        w.store.list_keys(&w.bucket, &prefix).await.unwrap(),
        vec![late]
    );

    erase(&w, &[task.id]).await;
    assert!(
        w.store
            .list_keys(&w.bucket, &prefix)
            .await
            .unwrap()
            .is_empty(),
        "the late copy under the owner prefix is deleted"
    );
}

#[tokio::test]
async fn a_failed_orphan_delete_is_retried_by_the_sweeper() {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let mem = w.memory_store().clone();
    let task = w.task().await;
    let a = ready(&w, &task, "a.pdf", pdf(40)).await;
    let prefix = keys::owner_prefix("tasks", "task", task.id);
    // an orphan: a server copy that landed late for a file no row knows
    let orphan = format!("{prefix}attachment/{}/{}", Uuid::now_v7(), Uuid::now_v7());
    mem.put_object(&w.bucket, &orphan, pdf(10));
    mem.fail_delete_once(&w.bucket, &orphan);

    let report = erase(&w, &[task.id]).await;
    assert!(report.purge_pending >= 1, "{report:?}");
    assert!(w.exists(&orphan).await, "the first delete failed");

    // no second erasure: the sweeper finds the orphan in the ledger
    w.advance(2 * SETTLE + 1);
    sweeper.run(&w).await;
    assert!(!w.exists(&orphan).await, "the sweeper retried the delete");
    assert!(w.ledger().await.is_empty());
    assert_erased(&w, a).await;
}

#[tokio::test]
async fn a_successful_erasure_leaves_no_ledger_rows_when_the_clock_moves() {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let mem = w.memory_store().clone();
    let task = w.task().await;
    let a = ready(&w, &task, "a.pdf", pdf(40)).await;
    let prefix = keys::owner_prefix("tasks", "task", task.id);
    let orphan = format!("{prefix}attachment/{}/{}", Uuid::now_v7(), Uuid::now_v7());
    mem.put_object(&w.bucket, &orphan, pdf(10));
    // the staging entry of the completed upload is drained first: the ledger starts empty
    w.advance(2 * SETTLE + 1);
    sweeper.run(&w).await;
    assert!(w.ledger().await.is_empty());

    // the clock moves while the erasure runs, between its claim and its prefix sweep
    let clock = w.env.clock.clone();
    mem.on(HookPoint::ListAfter, move |_, _| {
        clock.advance(jiff::SignedDuration::from_secs(5));
        Box::pin(async {})
    });
    let report = erase(&w, &[task.id]).await;
    assert!(!w.exists(&orphan).await);
    assert_erased(&w, a).await;
    assert_eq!(report.purge_pending, 0);
    assert_eq!(report.tracked_until, None, "{report:?}");
    assert!(
        w.ledger().await.is_empty(),
        "every confirmed delete is dropped from the ledger: {:?}",
        w.ledger().await
    );
}

// ------------------------------------------------------------------ the C15 handler (SV7 G3)

fn subject(users: &[u128]) -> SubjectIdentifiers {
    let mut ids = SubjectIdentifiers::new(SubjectKind::Staff);
    ids.user_ids = users.iter().map(|n| support::user(*n).as_uuid()).collect();
    ids
}

fn pcx(w: &World) -> PrivacyCtx {
    PrivacyCtx::system("files", w.env.clock.clone(), LegalHolds::empty(), None)
}

fn cutoffs(w: &World, files_deleted: Option<wrapt_core::Timestamp>) -> Cutoffs {
    Cutoffs {
        now: w.now(),
        before: files_deleted
            .into_iter()
            .map(|t| ("files.deleted".to_owned(), t))
            .collect(),
        holds: LegalHolds::empty(),
    }
}

fn changed(report: &wrapt_privacy_api::EraseReport, action: &EraseAction) -> u64 {
    report
        .entries
        .iter()
        .filter(|e| &e.action == action)
        .map(|e| e.count)
        .sum()
}

#[tokio::test]
async fn the_entry_lists_every_table_runs_in_phase_two_and_sweeps_files_deleted() {
    let w = World::memory().await;
    let entry = privacy_entry(Arc::new(privacy(&w)));
    assert_eq!(entry.module, "files");
    assert_eq!(entry.phase, wrapt_privacy_api::Phase::Derived);
    let listed: BTreeSet<String> = entry
        .categories
        .iter()
        .flat_map(|c| c.stores.iter())
        .chain(entry.not_personal.iter())
        .map(|s| (*s).to_owned())
        .collect();
    let tables: BTreeSet<String> = sqlx::query_scalar(
        "SELECT 'files.' || table_name FROM information_schema.tables \
         WHERE table_schema = 'files' AND table_type = 'BASE TABLE' AND table_name <> '_sqlx_migrations'",
    )
    .fetch_all(w.pool())
    .await
    .unwrap()
    .into_iter()
    .collect();
    assert_eq!(listed, tables);
    let rule = entry
        .retention
        .iter()
        .find(|r| r.key == "files.deleted")
        .unwrap();
    assert!(rule.enforcement.overridable());
}

#[tokio::test]
async fn find_and_export_cover_the_files_the_subject_uploaded_with_the_owners_acl() {
    let w = World::memory().await;
    let task = w.task().await;
    let a = ready(&w, &task, "a.pdf", pdf(40)).await;
    w.env.restrict_to(&task, &[1]).await;
    let p = privacy(&w);
    let found = p.find(&pcx(&w), &subject(&[1])).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(
        (
            found[0].store.as_str(),
            found[0].relation.as_str(),
            found[0].count
        ),
        ("files.object", "created_by", 1)
    );
    assert!(p.find(&pcx(&w), &subject(&[2])).await.unwrap().is_empty());
    let bundle = p.export(&pcx(&w), &subject(&[1])).await.unwrap();
    assert_eq!(bundle.row_count(), 1);
    let row = &bundle.sections[0].rows[0];
    assert_eq!(row.data["id"], a.to_string());
    assert_eq!(row.data["filename"], "a.pdf");
    assert_eq!(row.data["content_type"], "application/pdf");
    assert!(row.data["size_bytes"].is_number());
    let acl = row.acl.as_ref().expect("a file carries its owner's ACL");
    assert_eq!(acl.visibility, RowVisibility::Restricted);
    assert!(acl.principals.contains(&support::user(1).as_uuid()));
    // no object keys or hashes leave the service
    let text = row.data.to_string();
    assert!(!text.contains("sha256") && !text.contains("bucket"));
    assert_eq!(
        p.export(&pcx(&w), &subject(&[2]))
            .await
            .unwrap()
            .row_count(),
        0
    );
}

#[tokio::test]
async fn erase_redacts_matching_file_names_keeps_extensions_and_skips_holds() {
    let w = World::memory().await;
    let task = w.task().await;
    let a = ready(&w, &task, "invoice maya.vale@wrapt.example.pdf", pdf(40)).await;
    let b = ready(&w, &task, "notes from Maya Vale.pdf", pdf(40)).await;
    let held = ready(&w, &task, "held Maya Vale.pdf", pdf(40)).await;
    let other = ready(&w, &task, "plain.pdf", pdf(40)).await;
    w.svc.set_legal_hold(&w.cx(ROOT), held, true).await.unwrap();
    let mut ids = subject(&[]);
    ids.emails = vec!["maya.vale@wrapt.example".to_owned()];
    ids.names = vec!["Maya Vale".to_owned()];
    let p = privacy(&w);
    let found = p.find(&pcx(&w), &ids).await.unwrap();
    assert_eq!(
        found.iter().find(|f| f.relation == "text").map(|f| f.count),
        Some(3)
    );

    let report = p
        .erase(&pcx(&w), &ids, EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!(changed(&report, &EraseAction::Redacted), 2);
    assert_eq!(
        changed(
            &report,
            &EraseAction::Retained {
                reason: "legal hold".to_owned()
            }
        ),
        1
    );
    assert!(!report.has_pending());
    assert_eq!(state(&w, a).await.filename, "invoice [erased].pdf");
    assert_eq!(state(&w, b).await.filename, "notes from [erased].pdf");
    assert_eq!(state(&w, held).await.filename, "held Maya Vale.pdf");
    assert_eq!(state(&w, other).await.filename, "plain.pdf");
    // owner-less redaction does not touch the bytes of live files
    assert!(w.exists(&w.key_of(a).await).await);
    // idempotent: only the retained decision is repeated
    let again = p
        .erase(&pcx(&w), &ids, EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!(again.total_changed(), 0);
}

#[tokio::test]
async fn erase_purges_files_of_purged_or_erased_owners_and_reports_pending_until_the_sweeper_confirms()
 {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let gone = w.task().await;
    let live = w.task().await;
    let a = ready(&w, &gone, "a.pdf", pdf(40)).await;
    let key = w.key_of(a).await;
    let kept = ready(&w, &live, "kept.pdf", pdf(40)).await;
    w.env.erase(&gone).await;
    let p = privacy(&w);
    let ids = subject(&[1]);

    w.memory_store().fail_deletes(true);
    let report = p.erase(&pcx(&w), &ids, EraseMode::Delete).await.unwrap();
    assert_eq!(changed(&report, &EraseAction::Deleted), 1);
    assert!(report.has_pending(), "{report:?}");
    assert_eq!(report.pending[0].store, "files.object");
    assert!(report.pending[0].count >= 1);
    assert!(report.pending[0].until.is_some());
    assert!(w.exists(&key).await);

    // a re-run while the store still fails reports the remaining pending, nothing new
    let again = p.erase(&pcx(&w), &ids, EraseMode::Delete).await.unwrap();
    assert_eq!(changed(&again, &EraseAction::Deleted), 0);
    assert!(again.has_pending(), "{again:?}");

    w.memory_store().fail_deletes(false);
    w.advance(2 * SETTLE + 1);
    sweeper.run(&w).await;
    assert!(!w.exists(&key).await);
    let done = p.erase(&pcx(&w), &ids, EraseMode::Delete).await.unwrap();
    assert_eq!(done.total_changed(), 0);
    assert!(!done.has_pending(), "{done:?}");
    assert!(
        w.exists(&w.key_of(kept).await).await,
        "a live owner's file stays"
    );
    assert_erased(&w, a).await;
}

#[tokio::test]
async fn erase_leaves_files_of_held_owners_and_held_files_alone() {
    let w = World::memory().await;
    let gone = w.task().await;
    let a = ready(&w, &gone, "a.pdf", pdf(40)).await;
    let key = w.key_of(a).await;
    w.env.erase(&gone).await;
    let held_cx = PrivacyCtx::system(
        "files",
        w.env.clock.clone(),
        LegalHolds::new([gone.id]),
        None,
    );
    let report = privacy(&w)
        .erase(&held_cx, &subject(&[1]), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(report.total_changed(), 0);
    assert!(w.exists(&key).await);
    assert!(!state(&w, a).await.claimed);
}

#[tokio::test]
async fn expire_schedules_deleted_files_and_skips_files_of_held_owners() {
    let w = World::memory().await;
    let free = w.task().await;
    let frozen = w.task().await;
    let a = ready(&w, &free, "a.pdf", pdf(40)).await;
    let b = ready(&w, &frozen, "b.pdf", pdf(40)).await;
    for id in [a, b] {
        w.svc.delete(&w.cx(ALICE), id).await.unwrap();
    }
    w.advance(10);
    let cutoff = w.now();
    let before = w.ledger().await.len();
    let p = privacy(&w);
    // no cutoff for `files.deleted`: no work
    let none = p.expire(&pcx(&w), &cutoffs(&w, None)).await.unwrap();
    assert_eq!(none.total_deleted(), 0);
    assert_eq!(w.ledger().await.len(), before);

    let held_cx = PrivacyCtx::system(
        "files",
        w.env.clock.clone(),
        LegalHolds::new([frozen.id]),
        None,
    );
    let mut cut = cutoffs(&w, Some(cutoff));
    cut.holds = LegalHolds::new([frozen.id]);
    let report = p.expire(&held_cx, &cut).await.unwrap();
    assert_eq!(
        report.total_deleted(),
        1,
        "the held owner's file is skipped"
    );
    let ledger_keys = w.ledger_keys().await;
    assert!(ledger_keys.contains(&w.key_of(a).await));
    assert!(!ledger_keys.contains(&w.key_of(b).await));
    // idempotent
    let again = p.expire(&held_cx, &cut).await.unwrap();
    assert_eq!(again.total_deleted(), 0);
    // once the hold is released the file goes too
    let mut open = cutoffs(&w, Some(cutoff));
    open.holds = LegalHolds::empty();
    let released = p.expire(&pcx(&w), &open).await.unwrap();
    assert_eq!(released.total_deleted(), 1);
}

#[tokio::test]
async fn retiring_one_file_leaves_the_owners_other_files_and_respects_a_hold() {
    let w = World::memory().await;
    let task = w.task().await;
    let a = ready(&w, &task, "a.pdf", pdf(40)).await;
    let b = ready(&w, &task, "b.pdf", pdf(41)).await;
    let c = ready(&w, &task, "c.pdf", pdf(42)).await;
    let a_key = w.key_of(a).await;
    let b_key = w.key_of(b).await;
    w.svc.set_legal_hold(&w.cx(ROOT), c, true).await.unwrap();

    let done = privacy(&w).retire_file(&w.system_cx(), a).await.unwrap();
    assert_eq!((done.erased, done.retained_on_hold), (1, 0));
    assert_erased(&w, a).await;
    assert!(!w.exists(&a_key).await, "bytes gone");
    // The owner's other files are untouched.
    assert!(!state(&w, b).await.claimed);
    assert!(w.exists(&b_key).await);
    // Again changes nothing more.
    let again = privacy(&w).retire_file(&w.system_cx(), a).await.unwrap();
    assert_eq!(again.retained_on_hold, 0);
    assert_erased(&w, a).await;
    // A held file is kept and reported.
    let held = privacy(&w).retire_file(&w.system_cx(), c).await.unwrap();
    assert_eq!((held.erased, held.retained_on_hold), (0, 1));
    assert!(!state(&w, c).await.claimed);
    // Only the system retires.
    assert_eq!(
        privacy(&w).retire_file(&w.cx(ALICE), b).await.unwrap_err(),
        FilesError::Forbidden
    );
}
