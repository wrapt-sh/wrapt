//! Concurrent completions of one single upload (plan D7): attempts never overwrite or delete
//! each other's bytes, and the winner is chosen in the database.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use support::service::{Gates, World, pdf, png, register};
use support::{ALICE, Mod};
use uuid::Uuid;
use wrapt_files_api::{FilesError, FilesService, Purpose};

/// Registers a 60-byte upload of `purpose` and puts `a` at the staging key.
async fn staged(
    w: &World,
    purpose: Purpose,
    a: Vec<u8>,
) -> (support::Entity, wrapt_files_api::UploadTicket) {
    let task = w.task().await;
    let mut req = register(&task, "a.bin", "application/octet-stream", 60);
    req.purpose = purpose;
    let t = w.svc.register_upload(&w.cx(ALICE), req).await.unwrap();
    w.put_single(&t, a).await;
    (task, t)
}

fn spawn_complete(
    svc: &Arc<dyn FilesService>,
    cx: &wrapt_core::Ctx,
    id: Uuid,
) -> tokio::task::JoinHandle<Result<wrapt_files_api::FileMeta, FilesError>> {
    let (svc, cx) = (svc.clone(), cx.clone());
    tokio::spawn(async move { svc.complete_upload(&cx, id, vec![]).await })
}

/// Every key under the owner's prefix is the published key or a ledger key, and no attempt row
/// is left behind.
async fn assert_tracked(w: &World, owner: &support::Entity, id: Uuid) {
    let published = w.key_of(id).await;
    let ledger = w.ledger_keys().await;
    let prefix = format!("tasks/task/{}/", owner.id);
    for key in w.store.list_keys(&w.bucket, &prefix).await.unwrap() {
        assert!(
            key == published || ledger.contains(&key),
            "untracked key {key}; published {published}; ledger {ledger:?}"
        );
    }
    assert!(w.attempts().await.is_empty());
}

#[tokio::test]
async fn the_first_attempt_to_commit_wins_and_the_other_answers_its_file() {
    let w = World::memory().await;
    let (task, t) = staged(&w, Purpose::Attachment, pdf(60)).await;
    let gates = Gates::on_attempt_heads(w.memory_store(), 2);
    let cx = w.cx(ALICE);
    // A copies and verifies bytes A, then waits before it commits
    let a = spawn_complete(&w.svc, &cx, t.upload_id);
    gates.wait_reached(0).await;
    // the client rewrites staging with B; B's attempt copies B and waits too
    let mut b_bytes = pdf(60);
    b_bytes[20] = b'#';
    w.put_single(&t, b_bytes.clone()).await;
    let b = spawn_complete(&w.svc, &cx, t.upload_id);
    gates.wait_reached(1).await;
    assert_eq!(
        w.attempts().await.len(),
        2,
        "both attempts are tracked before they commit"
    );
    // A commits first and wins
    gates.release(0);
    let meta_a = a.await.unwrap().unwrap();
    gates.release(1);
    let meta_b = b.await.unwrap().unwrap();
    assert_eq!(meta_a, meta_b, "the loser answers the winner's file");
    // the served bytes and metadata stay A's
    let key = w.key_of(t.upload_id).await;
    assert_eq!(w.object(&key).await.unwrap(), pdf(60));
    assert_eq!(meta_a.size_bytes, 60);
    // B's attempt key is the one retired, and it is in the ledger
    let ledger = w.ledger().await;
    let superseded: Vec<_> = ledger.iter().filter(|l| l.reason == "superseded").collect();
    assert_eq!(superseded.len(), 1, "{ledger:?}");
    assert_ne!(superseded[0].key, key);
    assert_eq!(superseded[0].not_before, w.now());
    assert_tracked(&w, &task, t.upload_id).await;
    // the winner's object was never deleted
    assert!(w.exists(&key).await);
}

#[tokio::test]
async fn when_the_second_attempt_commits_first_it_wins_and_the_first_is_retired() {
    let w = World::memory().await;
    let (task, t) = staged(&w, Purpose::Attachment, pdf(60)).await;
    let gates = Gates::on_attempt_heads(w.memory_store(), 2);
    let cx = w.cx(ALICE);
    let a = spawn_complete(&w.svc, &cx, t.upload_id);
    gates.wait_reached(0).await;
    let mut b_bytes = pdf(60);
    b_bytes[30] = b'#';
    w.put_single(&t, b_bytes.clone()).await;
    gates.release(1);
    let meta_b = {
        let b = spawn_complete(&w.svc, &cx, t.upload_id);
        b.await.unwrap().unwrap()
    };
    let key = w.key_of(t.upload_id).await;
    assert_eq!(w.object(&key).await.unwrap(), b_bytes);
    gates.release(0);
    let meta_a = a.await.unwrap().unwrap();
    assert_eq!(meta_a, meta_b);
    assert_eq!(
        w.object(&key).await.unwrap(),
        b_bytes,
        "B's bytes stay served"
    );
    let ledger = w.ledger().await;
    let superseded: Vec<_> = ledger.iter().filter(|l| l.reason == "superseded").collect();
    assert_eq!(superseded.len(), 1, "{ledger:?}");
    assert_ne!(superseded[0].key, key);
    assert_tracked(&w, &task, t.upload_id).await;
}

#[tokio::test]
async fn a_loser_whose_verification_fails_never_deletes_the_winners_object() {
    let w = World::memory().await;
    // purpose image: A is a PNG, B (written after A was copied) is a PDF
    let (task, t) = staged(&w, Purpose::Image, png(60)).await;
    let gates = Gates::on_attempt_heads(w.memory_store(), 2);
    let cx = w.cx(ALICE);
    let a = spawn_complete(&w.svc, &cx, t.upload_id);
    gates.wait_reached(0).await;
    w.put_single(&t, pdf(60)).await;
    gates.release(1);
    let err = spawn_complete(&w.svc, &cx, t.upload_id)
        .await
        .unwrap()
        .unwrap_err();
    match &err {
        FilesError::Invalid(errors) => assert_eq!(errors[0].pointer, "/purpose"),
        other => panic!("{other:?}"),
    }
    // B's failure left A's pending upload alone; A now wins
    assert_eq!(w.row(t.upload_id).await.1, "pending");
    gates.release(0);
    let meta = a.await.unwrap().unwrap();
    assert_eq!(meta.content_type, "image/png");
    let key = w.key_of(t.upload_id).await;
    assert_eq!(w.object(&key).await.unwrap(), png(60));
    assert_tracked(&w, &task, t.upload_id).await;
    let ledger = w.ledger().await;
    assert!(
        ledger
            .iter()
            .any(|l| l.reason == "superseded" && l.key != key),
        "{ledger:?}"
    );
}

#[tokio::test]
async fn an_attempt_that_finds_the_row_deleted_retires_only_its_own_key() {
    let w = World::memory().await;
    let (task, t) = staged(&w, Purpose::Attachment, pdf(60)).await;
    let gates = Gates::on_attempt_heads(w.memory_store(), 1);
    let cx = w.cx(ALICE);
    let a = spawn_complete(&w.svc, &cx, t.upload_id);
    gates.wait_reached(0).await;
    // the upload expires (what the sweeper does): the row becomes a tombstone
    sqlx::query("DELETE FROM files.upload WHERE object_id = $1")
        .bind(t.upload_id)
        .execute(w.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE files.object SET status = 'deleted', deleted_at = now() WHERE id = $1")
        .bind(t.upload_id)
        .execute(w.pool())
        .await
        .unwrap();
    gates.release(0);
    let err = a.await.unwrap().unwrap_err();
    assert_eq!(err, FilesError::NotFound);
    let ledger = w.ledger().await;
    let superseded: Vec<_> = ledger.iter().filter(|l| l.reason == "superseded").collect();
    assert_eq!(superseded.len(), 1, "{ledger:?}");
    assert!(
        superseded[0]
            .key
            .starts_with(&format!("tasks/task/{}/", task.id))
    );
    // the row's own key (staging) was never touched
    assert_eq!(
        w.key_of(t.upload_id).await,
        format!("incoming/{}", t.upload_id)
    );
    assert!(w.attempts().await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upload_authorized_before_the_owner_is_removed_is_refused_and_leaves_no_file() {
    let w = World::memory().await;
    let page = w.env.org_owner(Mod::Notes).await;
    let gate = w.notes.pause_uploads();
    let (svc, cx) = (w.svc.clone(), w.cx(ALICE));
    let req = register(&page, "a.bin", "application/octet-stream", 60);
    let upload = tokio::spawn(async move { svc.register_upload(&cx, req).await });
    // The owner's policy allowed it; the registration has not inserted anything yet.
    gate.reached().await;
    // The owner's module removes the owner, as a plugin purge does, and the removal commits.
    w.env.delete(&page).await;
    w.env.purge(&page).await;
    gate.release();
    assert_eq!(upload.await.unwrap().unwrap_err(), FilesError::NotFound);
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM files.object WHERE owner_id = $1")
        .bind(page.id)
        .fetch_one(w.env.test.admin())
        .await
        .unwrap();
    assert_eq!(left, 0, "no object under the removed owner");
}

/// The other half of `fence_set`: a purge of the owner's module waits for a file that is being
/// saved, and from then on no file is taken, whatever the module's policy says.
#[tokio::test(flavor = "multi_thread")]
async fn a_purge_waits_for_an_upload_in_flight_and_later_uploads_are_refused() {
    let w = World::memory().await;
    let page = w.env.org_owner(Mod::Notes).await;
    let gate = w.notes.pause_uploads();
    let (svc, cx) = (w.svc.clone(), w.cx(ALICE));
    let req = register(&page, "a.bin", "application/octet-stream", 60);
    let upload = tokio::spawn(async move { svc.register_upload(&cx, req).await });
    gate.reached().await;
    let admin = w.env.test.admin().clone();
    let purge = tokio::spawn(async move {
        sqlx::query("SELECT wrapt_api_v1.fence_set('notes')")
            .execute(&admin)
            .await
            .unwrap();
        let there: i64 = sqlx::query_scalar("SELECT count(*) FROM files.object")
            .fetch_one(&admin)
            .await
            .unwrap();
        there
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!purge.is_finished(), "the purge waits for the upload");
    gate.release();
    upload.await.unwrap().unwrap();
    assert_eq!(purge.await.unwrap(), 1, "and finds the file it saved");

    let late = register(&page, "b.bin", "application/octet-stream", 60);
    let refused = w.svc.register_upload(&w.cx(ALICE), late).await;
    assert_eq!(refused.unwrap_err(), FilesError::Forbidden);
    // Another module takes files as before.
    let task = w.task().await;
    let other = register(&task, "c.bin", "application/octet-stream", 60);
    w.svc.register_upload(&w.cx(ALICE), other).await.unwrap();
}
