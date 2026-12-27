//! The files service: register, complete, overwrite protection and multipart (plan task 7).
//! Garage where the plan says so, the versioned in-memory store elsewhere.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use support::service::{World, pdf, png, query_of, query_param, register, sha_hex, text};
use support::{ALICE, BOB};
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_files::testing::HookPoint;
use wrapt_files_api::{CompletedPart, FileStatus, FilesError, Purpose, UploadMode};

fn plus(ts: Timestamp, secs: i64) -> Timestamp {
    Timestamp::from_jiff(
        ts.as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(secs))
            .unwrap(),
    )
}

fn invalid_pointer(err: &FilesError) -> &str {
    match err {
        FilesError::Invalid(errors) => &errors[0].pointer,
        other => panic!("expected Invalid, got {other:?}"),
    }
}

// ------------------------------------------------------------------ registration

#[tokio::test]
async fn a_single_upload_targets_the_staging_key_with_urls_valid_for_an_hour() {
    let w = World::memory().await;
    let task = w.task().await;
    let ticket = w
        .svc
        .register_upload(
            &w.cx(ALICE),
            register(&task, "report.pdf", "application/pdf", 10),
        )
        .await
        .unwrap();
    assert_eq!(ticket.mode, UploadMode::Single);
    assert_eq!(ticket.parts.len(), 1);
    assert_eq!(ticket.parts[0].n, 1);
    let url = &ticket.parts[0].url;
    assert!(
        url.contains(&format!("incoming/{}", ticket.upload_id)),
        "{url}"
    );
    assert_eq!(
        query_param(query_of(url), "X-Amz-Expires").as_deref(),
        Some("3600")
    );
    assert_eq!(ticket.expires_at, plus(w.now(), 86_400));
    assert_eq!(
        w.url_expires_at(ticket.upload_id).await,
        plus(w.now(), 3600)
    );
    assert_eq!(
        w.key_of(ticket.upload_id).await,
        format!("incoming/{}", ticket.upload_id)
    );
    assert_eq!(w.row(ticket.upload_id).await.1, "pending");
}

#[tokio::test]
async fn a_multipart_upload_gets_one_url_per_part_bound_to_its_upload_id() {
    let w = World::memory().await;
    let task = w.task().await;
    let ticket = w
        .svc
        .register_upload(
            &w.cx(ALICE),
            register(&task, "big.bin", "application/octet-stream", 2050),
        )
        .await
        .unwrap();
    assert_eq!(ticket.mode, UploadMode::Multipart);
    assert_eq!(ticket.part_size, 100);
    assert_eq!(ticket.parts.len(), 21);
    let ns: Vec<u32> = ticket.parts.iter().map(|p| p.n).collect();
    assert_eq!(ns, (1..=21).collect::<Vec<_>>());
    let first = &ticket.parts[0].url;
    let mpu: String =
        sqlx::query_scalar("SELECT multipart_id FROM files.upload WHERE object_id = $1")
            .bind(ticket.upload_id)
            .fetch_one(w.pool())
            .await
            .unwrap();
    assert_eq!(query_param(query_of(first), "uploadId"), Some(mpu));
    assert_eq!(
        query_param(query_of(first), "partNumber").as_deref(),
        Some("1")
    );
    let key = w.key_of(ticket.upload_id).await;
    assert!(
        key.ends_with(&format!("/attachment/{}/multipart", ticket.upload_id)),
        "{key}"
    );
    assert!(
        key.starts_with(&format!("tasks/task/{}/", task.id)),
        "{key}"
    );
    assert_eq!(
        w.url_expires_at(ticket.upload_id).await,
        plus(w.now(), 3600)
    );
}

#[tokio::test]
async fn url_lifetime_is_capped_at_the_upload_expiry() {
    let w = World::memory_with(|c| c.upload_ttl_s = 600).await;
    let task = w.task().await;
    let ticket = w
        .svc
        .register_upload(&w.cx(ALICE), register(&task, "a.txt", "text/plain", 5))
        .await
        .unwrap();
    let url = &ticket.parts[0].url;
    assert_eq!(
        query_param(query_of(url), "X-Amz-Expires").as_deref(),
        Some("600")
    );
    assert_eq!(ticket.expires_at, plus(w.now(), 600));
    assert_eq!(w.url_expires_at(ticket.upload_id).await, plus(w.now(), 600));
}

#[tokio::test]
async fn invalid_registrations_name_their_fields() {
    let w = World::memory().await;
    let task = w.task().await;
    let cx = w.cx(ALICE);
    // sha256 only for single uploads
    let mut req = register(&task, "big.bin", "application/octet-stream", 2000);
    req.sha256 = Some(sha_hex(b"x"));
    let err = w.svc.register_upload(&cx, req).await.unwrap_err();
    assert_eq!(invalid_pointer(&err), "/sha256");
    // above the ceiling
    let req = register(
        &task,
        "huge.bin",
        "application/octet-stream",
        5 * 1024 * 1024 * 1024 + 1,
    );
    assert_eq!(
        invalid_pointer(&w.svc.register_upload(&cx, req).await.unwrap_err()),
        "/size"
    );
    // malformed fields
    let mut req = register(&task, "..", "application/pdf", 1);
    assert_eq!(
        invalid_pointer(&w.svc.register_upload(&cx, req.clone()).await.unwrap_err()),
        "/filename"
    );
    req.filename = "a.pdf".into();
    req.content_type = "not a type".into();
    assert_eq!(
        invalid_pointer(&w.svc.register_upload(&cx, req.clone()).await.unwrap_err()),
        "/content_type"
    );
    req.content_type = "application/pdf".into();
    req.sha256 = Some("ABC".into());
    assert_eq!(
        invalid_pointer(&w.svc.register_upload(&cx, req.clone()).await.unwrap_err()),
        "/sha256"
    );
    req.sha256 = None;
    req.owner_ref = "not a ref".into();
    assert_eq!(
        invalid_pointer(&w.svc.register_upload(&cx, req).await.unwrap_err()),
        "/owner_ref"
    );
    // nothing was written
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM files.object")
        .fetch_one(w.pool())
        .await
        .unwrap();
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn the_filename_is_sanitised_before_it_is_stored() {
    let w = World::memory().await;
    let task = w.task().await;
    let t = w
        .svc
        .register_upload(
            &w.cx(ALICE),
            register(&task, "../../etc/pa\u{202E}sswd.txt", "text/plain", 3),
        )
        .await
        .unwrap();
    w.put_single(&t, text(3)).await;
    let meta = w
        .svc
        .complete_upload(&w.cx(ALICE), t.upload_id, vec![])
        .await
        .unwrap();
    assert_eq!(meta.filename, "passwd.txt");
}

#[tokio::test]
async fn an_archived_owner_refuses_uploads_but_lists_its_files() {
    let w = World::memory().await;
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let t = w
        .svc
        .register_upload(&cx, register(&task, "a.pdf", "application/pdf", 12))
        .await
        .unwrap();
    w.put_single(&t, pdf(12)).await;
    w.svc
        .complete_upload(&cx, t.upload_id, vec![])
        .await
        .unwrap();
    w.env.archive(&task).await;
    let err = w
        .svc
        .register_upload(&cx, register(&task, "b.pdf", "application/pdf", 3))
        .await
        .unwrap_err();
    assert!(matches!(err, FilesError::Conflict(_)), "{err:?}");
    let files = w.svc.list_for_owner(&cx, &task.reference).await.unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].id, t.upload_id);
}

#[tokio::test]
async fn an_unavailable_store_makes_every_call_unavailable() {
    let w = World::unavailable().await;
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let id = Uuid::now_v7();
    let register_err = w
        .svc
        .register_upload(&cx, register(&task, "a.pdf", "application/pdf", 1))
        .await
        .unwrap_err();
    assert_eq!(register_err, FilesError::Unavailable);
    assert_eq!(
        w.svc.upload(&cx, id).await.unwrap_err(),
        FilesError::Unavailable
    );
    assert_eq!(
        w.svc.refresh_upload(&cx, id, None).await.unwrap_err(),
        FilesError::Unavailable
    );
    assert_eq!(
        w.svc.complete_upload(&cx, id, vec![]).await.unwrap_err(),
        FilesError::Unavailable
    );
    assert_eq!(
        w.svc.get(&cx, id).await.unwrap_err(),
        FilesError::Unavailable
    );
    assert_eq!(
        w.svc
            .list_for_owner(&cx, &task.reference)
            .await
            .unwrap_err(),
        FilesError::Unavailable
    );
    assert_eq!(
        w.svc.download_url(&cx, id).await.unwrap_err(),
        FilesError::Unavailable
    );
    assert_eq!(
        w.svc.delete(&cx, id).await.unwrap_err(),
        FilesError::Unavailable
    );
    assert_eq!(
        w.svc
            .set_legal_hold(&w.cx(support::ROOT), id, true)
            .await
            .unwrap_err(),
        FilesError::Unavailable
    );
}

// ------------------------------------------------------------------ completing a single upload

async fn sha_mismatch(w: World) {
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let good = pdf(64);
    let mut req = register(&task, "a.pdf", "application/pdf", 64);
    req.sha256 = Some(sha_hex(&good));
    let t = w.svc.register_upload(&cx, req).await.unwrap();
    w.put_single(&t, {
        let mut bad = pdf(64);
        bad[63] = b'!';
        bad
    })
    .await;
    let err = w
        .svc
        .complete_upload(&cx, t.upload_id, vec![])
        .await
        .unwrap_err();
    assert_eq!(invalid_pointer(&err), "/sha256");
    // the staging object stays; the corrected PUT through the same URL overwrites it
    assert!(w.exists(&format!("incoming/{}", t.upload_id)).await);
    w.put_single(&t, good.clone()).await;
    let meta = w
        .svc
        .complete_upload(&cx, t.upload_id, vec![])
        .await
        .unwrap();
    assert_eq!(meta.sha256, Some(sha_hex(&good)));
    assert_eq!(meta.status, FileStatus::Ready);
    assert!(w.attempts().await.is_empty());
}

#[tokio::test]
async fn sha256_mismatch_is_retryable_memory() {
    sha_mismatch(World::memory().await).await;
}

#[tokio::test]
async fn sha256_mismatch_is_retryable_garage() {
    if let Some(w) = World::garage().await {
        sha_mismatch(w).await;
    }
}

async fn size_mismatch(w: World) {
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let t = w
        .svc
        .register_upload(&cx, register(&task, "a.pdf", "application/pdf", 64))
        .await
        .unwrap();
    w.put_single(&t, pdf(63)).await;
    let err = w
        .svc
        .complete_upload(&cx, t.upload_id, vec![])
        .await
        .unwrap_err();
    assert_eq!(invalid_pointer(&err), "/size");
    w.put_single(&t, pdf(64)).await;
    let meta = w
        .svc
        .complete_upload(&cx, t.upload_id, vec![])
        .await
        .unwrap();
    assert_eq!(meta.size_bytes, 64);
}

#[tokio::test]
async fn size_mismatch_is_retryable_memory() {
    size_mismatch(World::memory().await).await;
}

#[tokio::test]
async fn size_mismatch_is_retryable_garage() {
    if let Some(w) = World::garage().await {
        size_mismatch(w).await;
    }
}

#[tokio::test]
async fn completing_before_the_put_is_a_conflict_and_leaves_nothing_behind() {
    let w = World::memory().await;
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let t = w
        .svc
        .register_upload(&cx, register(&task, "a.pdf", "application/pdf", 8))
        .await
        .unwrap();
    let err = w
        .svc
        .complete_upload(&cx, t.upload_id, vec![])
        .await
        .unwrap_err();
    assert!(matches!(err, FilesError::Conflict(_)), "{err:?}");
    assert!(w.attempts().await.is_empty());
    assert!(w.ledger().await.is_empty());
    assert_eq!(w.row(t.upload_id).await.1, "pending");
}

#[tokio::test]
async fn completing_twice_answers_the_same_file() {
    let w = World::memory().await;
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let t = w
        .svc
        .register_upload(&cx, register(&task, "a.pdf", "application/pdf", 20))
        .await
        .unwrap();
    w.put_single(&t, pdf(20)).await;
    let first = w
        .svc
        .complete_upload(&cx, t.upload_id, vec![])
        .await
        .unwrap();
    let second = w
        .svc
        .complete_upload(&cx, t.upload_id, vec![])
        .await
        .unwrap();
    assert_eq!(first, second);
    assert_eq!(first.id, t.upload_id);
    assert_eq!(first.owner_ref, task.reference.to_string());
    assert_eq!(
        first.content_url,
        format!("/api/v1/files/{}/content", t.upload_id)
    );
    assert_eq!(first.created_by, support::user(ALICE).as_uuid());
    assert!(!first.legal_hold && first.agent_ref.is_none());
    // exactly one published object under the owner's prefix, plus nothing tracked twice
    assert!(w.attempts().await.is_empty());
    assert!(!w.upload_row_exists(t.upload_id).await);
}

#[tokio::test]
async fn a_single_upload_publishes_an_attempt_key_and_ledgers_the_staging_key() {
    let w = World::memory().await;
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let t = w
        .svc
        .register_upload(&cx, register(&task, "a.pdf", "application/pdf", 20))
        .await
        .unwrap();
    let url_expires = w.url_expires_at(t.upload_id).await;
    w.put_single(&t, pdf(20)).await;
    w.svc
        .complete_upload(&cx, t.upload_id, vec![])
        .await
        .unwrap();
    let key = w.key_of(t.upload_id).await;
    assert!(
        key.starts_with(&format!(
            "tasks/task/{}/attachment/{}/",
            task.id, t.upload_id
        )),
        "{key}"
    );
    assert!(!key.ends_with("multipart") && !key.starts_with("incoming/"));
    assert_eq!(w.object(&key).await.unwrap(), pdf(20));
    let ledger = w.ledger().await;
    assert_eq!(ledger.len(), 1, "{ledger:?}");
    assert_eq!(ledger[0].key, format!("incoming/{}", t.upload_id));
    assert_eq!(ledger[0].reason, "staging");
    assert_eq!(ledger[0].not_before, plus(url_expires, 3600));
    assert_eq!(ledger[0].object_id, Some(t.upload_id));
    assert_eq!(ledger[0].multipart_id, None);
    // deleted at once, best effort
    assert!(!w.exists(&format!("incoming/{}", t.upload_id)).await);
}

#[tokio::test]
async fn sniffing_overrides_the_declared_type() {
    let w = World::memory().await;
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let t = w
        .svc
        .register_upload(&cx, register(&task, "a.pdf", "application/pdf", 30))
        .await
        .unwrap();
    w.put_single(&t, png(30)).await;
    let meta = w
        .svc
        .complete_upload(&cx, t.upload_id, vec![])
        .await
        .unwrap();
    assert_eq!(meta.content_type, "image/png");
    let t = w
        .svc
        .register_upload(&cx, register(&task, "b.html", "text/html", 9))
        .await
        .unwrap();
    w.put_single(&t, b"<script>1".to_vec()).await;
    let meta = w
        .svc
        .complete_upload(&cx, t.upload_id, vec![])
        .await
        .unwrap();
    assert_ne!(meta.content_type, "text/plain");
}

#[tokio::test]
async fn the_image_purpose_refuses_a_pdf_and_a_corrected_put_succeeds() {
    let w = World::memory().await;
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let mut req = register(&task, "pic.png", "image/png", 40);
    req.purpose = Purpose::Image;
    let t = w.svc.register_upload(&cx, req).await.unwrap();
    w.put_single(&t, pdf(40)).await;
    let err = w
        .svc
        .complete_upload(&cx, t.upload_id, vec![])
        .await
        .unwrap_err();
    assert_eq!(invalid_pointer(&err), "/purpose");
    assert_eq!(w.row(t.upload_id).await.1, "pending");
    w.put_single(&t, png(40)).await;
    let meta = w
        .svc
        .complete_upload(&cx, t.upload_id, vec![])
        .await
        .unwrap();
    assert_eq!(meta.content_type, "image/png");
    assert_eq!(meta.purpose, Purpose::Image);
}

// ------------------------------------------------------------------ overwrites

async fn overwrite_after_ready(w: World) {
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let original = pdf(128);
    let mut req = register(&task, "a.pdf", "application/pdf", 128);
    req.sha256 = Some(sha_hex(&original));
    let t = w.svc.register_upload(&cx, req).await.unwrap();
    w.put_single(&t, original.clone()).await;
    w.svc
        .complete_upload(&cx, t.upload_id, vec![])
        .await
        .unwrap();
    // the client still holds a valid PUT URL and writes other bytes through it
    w.put_single(&t, text(64)).await;
    let url = w.svc.download_url(&cx, t.upload_id).await.unwrap();
    let (bytes, headers) = w.fetch(&url.url).await;
    assert_eq!(sha_hex(&bytes), sha_hex(&original));
    assert_eq!(bytes.len(), 128);
    if !headers.is_empty() {
        let disposition = headers
            .iter()
            .find(|(k, _)| k == "content-disposition")
            .unwrap();
        assert!(disposition.1.starts_with("attachment;"), "{disposition:?}");
    }
    // and the metadata did not move
    let meta = w.svc.get(&cx, t.upload_id).await.unwrap();
    assert_eq!(meta.size_bytes, 128);
    assert_eq!(meta.content_type, "application/pdf");
    // the staging key, now rewritten, is in the ledger for the sweeper
    assert!(
        w.ledger_keys()
            .await
            .contains(&format!("incoming/{}", t.upload_id))
    );
}

#[tokio::test]
async fn an_overwrite_through_the_put_url_after_ready_changes_nothing_served_memory() {
    overwrite_after_ready(World::memory().await).await;
}

#[tokio::test]
async fn an_overwrite_through_the_put_url_after_ready_changes_nothing_served_garage() {
    if let Some(w) = World::garage().await {
        overwrite_after_ready(w).await;
    }
}

#[tokio::test]
async fn rewriting_staging_right_after_the_copy_read_it_changes_nothing() {
    let w = World::memory().await;
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let a = pdf(50);
    let mut req = register(&task, "a.pdf", "application/pdf", 50);
    req.sha256 = Some(sha_hex(&a));
    let t = w.svc.register_upload(&cx, req).await.unwrap();
    w.put_single(&t, a.clone()).await;
    let memory = w.memory_store().clone();
    let b = png(80);
    memory.on(HookPoint::CopyAfterRead, {
        let memory = memory.clone();
        move |bucket, key| {
            let (memory, bucket, key, b) =
                (memory.clone(), bucket.to_owned(), key.to_owned(), b.clone());
            Box::pin(async move { memory.put_object(&bucket, &key, b) })
        }
    });
    let meta = w
        .svc
        .complete_upload(&cx, t.upload_id, vec![])
        .await
        .unwrap();
    assert_eq!(meta.size_bytes, 50);
    assert_eq!(meta.content_type, "application/pdf");
    assert_eq!(meta.sha256, Some(sha_hex(&a)));
    assert_eq!(w.object(&w.key_of(t.upload_id).await).await.unwrap(), a);
}

#[tokio::test]
async fn rewriting_staging_between_head_and_copy_is_a_conflict() {
    let w = World::memory().await;
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let a = pdf(50);
    let t = w
        .svc
        .register_upload(&cx, register(&task, "a.pdf", "application/pdf", 50))
        .await
        .unwrap();
    w.put_single(&t, a).await;
    let memory = w.memory_store().clone();
    let b = text(50);
    let armed = Arc::new(AtomicBool::new(true));
    memory.on(HookPoint::HeadAfter, {
        let (memory, b, armed) = (memory.clone(), b.clone(), armed.clone());
        move |bucket, key| {
            let rewrite = key.starts_with("incoming/") && armed.swap(false, Ordering::SeqCst);
            let (memory, bucket, key, b) =
                (memory.clone(), bucket.to_owned(), key.to_owned(), b.clone());
            Box::pin(async move {
                if rewrite {
                    memory.put_object(&bucket, &key, b);
                }
            })
        }
    });
    let err = w
        .svc
        .complete_upload(&cx, t.upload_id, vec![])
        .await
        .unwrap_err();
    assert!(matches!(err, FilesError::Conflict(_)), "{err:?}");
    assert!(
        w.attempts().await.is_empty(),
        "nothing was copied, so nothing is tracked"
    );
    assert!(w.ledger().await.is_empty());
    // the client may simply complete again: the staging bytes are now B
    let meta = w
        .svc
        .complete_upload(&cx, t.upload_id, vec![])
        .await
        .unwrap();
    assert_eq!(w.object(&w.key_of(meta.id).await).await.unwrap(), b);
}

// ------------------------------------------------------------------ multipart

async fn upload_parts(
    w: &World,
    parts: &[wrapt_files_api::PartUrl],
    data: &[u8],
    part_size: usize,
) -> Vec<CompletedPart> {
    let mut done = Vec::new();
    for part in parts {
        let from = (part.n as usize - 1) * part_size;
        let to = (from + part_size).min(data.len());
        if from >= data.len() {
            break;
        }
        let etag = w.put_part(part, data[from..to].to_vec()).await;
        done.push(CompletedPart { n: part.n, etag });
    }
    done
}

#[tokio::test]
async fn multipart_upload_resumes_after_the_urls_expired() {
    let w = World::memory().await;
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let data = pdf(250);
    let t = w
        .svc
        .register_upload(&cx, register(&task, "big.pdf", "application/pdf", 250))
        .await
        .unwrap();
    assert_eq!(t.parts.len(), 3);
    let first_two = upload_parts(&w, &t.parts[..2], &data, 100).await;
    let state = w.svc.upload(&cx, t.upload_id).await.unwrap();
    assert_eq!(state.mode, UploadMode::Multipart);
    assert_eq!(state.part_count, 3);
    assert_eq!(state.status, FileStatus::Pending);
    assert_eq!(state.uploaded_parts.len(), 2);
    for (up, done) in state.uploaded_parts.iter().zip(&first_two) {
        assert_eq!(
            (up.n, up.etag.as_str(), up.size),
            (done.n, done.etag.as_str(), 100)
        );
    }
    // the clock passes the original URLs' expiry
    w.advance(3601);
    let urls = w.svc.refresh_upload(&cx, t.upload_id, None).await.unwrap();
    assert_eq!(urls.parts.len(), 1);
    assert_eq!(urls.parts[0].n, 3);
    assert_eq!(urls.expires_at, t.expires_at);
    assert_eq!(
        query_param(query_of(&urls.parts[0].url), "X-Amz-Expires").as_deref(),
        Some("3600")
    );
    assert_eq!(w.url_expires_at(t.upload_id).await, plus(w.now(), 3600));
    let third = upload_parts(&w, &urls.parts, &data, 100).await;
    let mut all = first_two;
    all.extend(third);
    let meta = w.svc.complete_upload(&cx, t.upload_id, all).await.unwrap();
    assert_eq!(meta.size_bytes, 250);
    let url = w.svc.download_url(&cx, t.upload_id).await.unwrap();
    assert_eq!(w.fetch(&url.url).await.0, data);
    assert!(!w.upload_row_exists(t.upload_id).await);
    assert_eq!(
        w.key_of(t.upload_id).await.rsplit('/').next(),
        Some("multipart")
    );
}

#[tokio::test]
async fn refresh_can_name_parts_and_rejects_unknown_ones() {
    let w = World::memory().await;
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let t = w
        .svc
        .register_upload(&cx, register(&task, "big.pdf", "application/pdf", 250))
        .await
        .unwrap();
    let urls = w
        .svc
        .refresh_upload(&cx, t.upload_id, Some(vec![2]))
        .await
        .unwrap();
    assert_eq!(urls.parts.iter().map(|p| p.n).collect::<Vec<_>>(), vec![2]);
    let err = w
        .svc
        .refresh_upload(&cx, t.upload_id, Some(vec![4]))
        .await
        .unwrap_err();
    assert_eq!(invalid_pointer(&err), "/parts");
    let err = w
        .svc
        .refresh_upload(&cx, t.upload_id, Some(vec![0]))
        .await
        .unwrap_err();
    assert_eq!(invalid_pointer(&err), "/parts");
    // another user cannot refresh
    assert_eq!(
        w.svc
            .refresh_upload(&w.cx(BOB), t.upload_id, None)
            .await
            .unwrap_err(),
        FilesError::NotFound
    );
}

#[tokio::test]
async fn a_short_middle_part_is_refused_before_finalising_and_can_be_fixed() {
    let w = World::memory().await;
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let data = pdf(250);
    let t = w
        .svc
        .register_upload(&cx, register(&task, "big.pdf", "application/pdf", 250))
        .await
        .unwrap();
    let e1 = w.put_part(&t.parts[0], data[..100].to_vec()).await;
    let e2 = w.put_part(&t.parts[1], data[100..150].to_vec()).await; // 50 bytes: short
    let e3 = w.put_part(&t.parts[2], data[200..].to_vec()).await;
    let parts = vec![
        CompletedPart {
            n: 1,
            etag: e1.clone(),
        },
        CompletedPart { n: 2, etag: e2 },
        CompletedPart {
            n: 3,
            etag: e3.clone(),
        },
    ];
    let err = w
        .svc
        .complete_upload(&cx, t.upload_id, parts)
        .await
        .unwrap_err();
    assert_eq!(invalid_pointer(&err), "/parts");
    // the multipart upload is still live: nothing assembled, row still pending
    assert_eq!(w.row(t.upload_id).await.1, "pending");
    assert!(!w.exists(&w.key_of(t.upload_id).await).await);
    let urls = w
        .svc
        .refresh_upload(&cx, t.upload_id, Some(vec![2]))
        .await
        .unwrap();
    let e2 = w.put_part(&urls.parts[0], data[100..200].to_vec()).await;
    let parts = vec![
        CompletedPart { n: 1, etag: e1 },
        CompletedPart { n: 2, etag: e2 },
        CompletedPart { n: 3, etag: e3 },
    ];
    let meta = w
        .svc
        .complete_upload(&cx, t.upload_id, parts)
        .await
        .unwrap();
    assert_eq!(meta.size_bytes, 250);
}

#[tokio::test]
async fn a_wrong_etag_or_a_missing_part_is_refused_naming_the_parts() {
    let w = World::memory().await;
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let data = pdf(250);
    let t = w
        .svc
        .register_upload(&cx, register(&task, "big.pdf", "application/pdf", 250))
        .await
        .unwrap();
    let e1 = w.put_part(&t.parts[0], data[..100].to_vec()).await;
    let e2 = w.put_part(&t.parts[1], data[100..200].to_vec()).await;
    // part 3 never uploaded; part 2 with a wrong etag
    let parts = vec![
        CompletedPart {
            n: 1,
            etag: e1.clone(),
        },
        CompletedPart {
            n: 2,
            etag: "\"nope\"".into(),
        },
        CompletedPart {
            n: 3,
            etag: "\"missing\"".into(),
        },
    ];
    let err = w
        .svc
        .complete_upload(&cx, t.upload_id, parts)
        .await
        .unwrap_err();
    match &err {
        FilesError::Invalid(errors) => {
            assert_eq!(errors[0].pointer, "/parts");
            assert!(
                errors[0].message.contains('2') && errors[0].message.contains('3'),
                "{errors:?}"
            );
        }
        other => panic!("{other:?}"),
    }
    // parts are required for multipart
    assert_eq!(
        invalid_pointer(
            &w.svc
                .complete_upload(&cx, t.upload_id, vec![])
                .await
                .unwrap_err()
        ),
        "/parts"
    );
    let _ = e2;
}

#[tokio::test]
async fn parts_are_refused_for_a_single_upload() {
    let w = World::memory().await;
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let t = w
        .svc
        .register_upload(&cx, register(&task, "a.pdf", "application/pdf", 9))
        .await
        .unwrap();
    w.put_single(&t, pdf(9)).await;
    let err = w
        .svc
        .complete_upload(
            &cx,
            t.upload_id,
            vec![CompletedPart {
                n: 1,
                etag: "\"x\"".into(),
            }],
        )
        .await
        .unwrap_err();
    assert_eq!(invalid_pointer(&err), "/parts");
    assert!(w.attempts().await.is_empty());
}

#[tokio::test]
async fn a_crash_after_the_store_finalised_is_completed_by_a_retry() {
    let w = World::memory().await;
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let data = pdf(250);
    let t = w
        .svc
        .register_upload(&cx, register(&task, "big.pdf", "application/pdf", 250))
        .await
        .unwrap();
    let done = upload_parts(&w, &t.parts, &data, 100).await;
    // the server finalised the upload and crashed before step 3
    let key = w.key_of(t.upload_id).await;
    let mpu: String =
        sqlx::query_scalar("SELECT multipart_id FROM files.upload WHERE object_id = $1")
            .bind(t.upload_id)
            .fetch_one(w.pool())
            .await
            .unwrap();
    w.store
        .complete_multipart(&w.bucket, &key, &mpu, &done)
        .await
        .unwrap();
    let meta = w.svc.complete_upload(&cx, t.upload_id, done).await.unwrap();
    assert_eq!(meta.size_bytes, 250);
    assert_eq!(w.object(&key).await.unwrap(), data);
}

#[tokio::test]
async fn a_multipart_image_that_is_not_one_is_a_terminal_failure() {
    let w = World::memory().await;
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let data = pdf(250);
    let mut req = register(&task, "pic.png", "image/png", 250);
    req.purpose = Purpose::Image;
    let t = w.svc.register_upload(&cx, req).await.unwrap();
    let key = w.key_of(t.upload_id).await;
    let mpu: String =
        sqlx::query_scalar("SELECT multipart_id FROM files.upload WHERE object_id = $1")
            .bind(t.upload_id)
            .fetch_one(w.pool())
            .await
            .unwrap();
    let done = upload_parts(&w, &t.parts, &data, 100).await;
    let err = w
        .svc
        .complete_upload(&cx, t.upload_id, done)
        .await
        .unwrap_err();
    assert_eq!(invalid_pointer(&err), "/purpose");
    assert_eq!(w.row(t.upload_id).await.1, "deleted");
    assert!(!w.upload_row_exists(t.upload_id).await);
    let ledger = w.ledger().await;
    assert_eq!(ledger.len(), 1, "{ledger:?}");
    assert_eq!(ledger[0].key, key);
    assert_eq!(ledger[0].reason, "deleted");
    assert_eq!(ledger[0].multipart_id.as_deref(), Some(mpu.as_str()));
    assert_eq!(ledger[0].object_id, Some(t.upload_id));
    assert_eq!(
        w.svc.get(&cx, t.upload_id).await.unwrap_err(),
        FilesError::NotFound
    );
    // a later complete finds nothing
    assert_eq!(
        w.svc
            .complete_upload(&cx, t.upload_id, vec![])
            .await
            .unwrap_err(),
        FilesError::NotFound
    );
}

#[tokio::test]
async fn two_concurrent_multipart_completes_answer_the_same_file() {
    let w = World::memory().await;
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let data = pdf(250);
    let t = w
        .svc
        .register_upload(&cx, register(&task, "big.pdf", "application/pdf", 250))
        .await
        .unwrap();
    let done = upload_parts(&w, &t.parts, &data, 100).await;
    let (a, b) = tokio::join!(
        w.svc.complete_upload(&cx, t.upload_id, done.clone()),
        w.svc.complete_upload(&cx, t.upload_id, done.clone())
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a, b);
    assert_eq!(w.object(&w.key_of(t.upload_id).await).await.unwrap(), data);
    assert!(w.ledger().await.is_empty());
}

#[tokio::test]
async fn refreshing_a_single_upload_issues_a_fresh_url_for_the_staging_key() {
    let w = World::memory().await;
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let t = w
        .svc
        .register_upload(&cx, register(&task, "a.pdf", "application/pdf", 9))
        .await
        .unwrap();
    w.advance(3000);
    let urls = w
        .svc
        .refresh_upload(&cx, t.upload_id, Some(vec![1]))
        .await
        .unwrap();
    assert_eq!(urls.parts.len(), 1);
    assert!(
        urls.parts[0]
            .url
            .contains(&format!("incoming/{}", t.upload_id))
    );
    assert_eq!(w.url_expires_at(t.upload_id).await, plus(w.now(), 3600));
    // the default is every part not uploaded yet
    let urls = w.svc.refresh_upload(&cx, t.upload_id, None).await.unwrap();
    assert_eq!(urls.parts.len(), 1);
    w.put_single(&t, pdf(9)).await;
    let state = w.svc.upload(&cx, t.upload_id).await.unwrap();
    assert_eq!(state.uploaded_parts.len(), 1);
    assert_eq!(state.uploaded_parts[0].size, 9);
    let urls = w.svc.refresh_upload(&cx, t.upload_id, None).await.unwrap();
    assert!(urls.parts.is_empty());
}

// ------------------------------------------------------------------ Garage round trip

#[tokio::test]
async fn garage_round_trip_register_put_complete_download() {
    let Some(w) = World::garage().await else {
        return;
    };
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let data = png(4096);
    let t = w
        .svc
        .register_upload(&cx, register(&task, "pic.png", "image/png", 4096))
        .await
        .unwrap();
    w.put_single(&t, data.clone()).await;
    let meta = w
        .svc
        .complete_upload(&cx, t.upload_id, vec![])
        .await
        .unwrap();
    assert_eq!(meta.content_type, "image/png");
    let url = w.svc.download_url(&cx, meta.id).await.unwrap();
    let (bytes, headers) = w.fetch(&url.url).await;
    assert_eq!(bytes, data);
    let get = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    };
    assert_eq!(get("content-type").as_deref(), Some("image/png"));
    assert!(get("content-disposition").unwrap().starts_with("inline;"));
}

#[tokio::test]
async fn garage_multipart_with_real_five_mib_parts() {
    let Some(w) = World::garage().await else {
        return;
    };
    let task = w.task().await;
    let cx = w.cx(ALICE);
    let part = 5 * 1024 * 1024;
    let data = pdf(2 * part + 1000);
    let t = w
        .svc
        .register_upload(
            &cx,
            register(&task, "big.pdf", "application/pdf", data.len() as u64),
        )
        .await
        .unwrap();
    assert_eq!(t.mode, UploadMode::Multipart);
    assert_eq!(t.parts.len(), 3);
    let first = upload_parts(&w, &t.parts[..1], &data, part).await;
    // a client resuming: state lists part 1, refresh gives the other two
    let state = w.svc.upload(&cx, t.upload_id).await.unwrap();
    assert_eq!(state.uploaded_parts.len(), 1);
    assert_eq!(state.uploaded_parts[0].size, part as u64);
    let urls = w.svc.refresh_upload(&cx, t.upload_id, None).await.unwrap();
    assert_eq!(
        urls.parts.iter().map(|p| p.n).collect::<Vec<_>>(),
        vec![2, 3]
    );
    let mut rest = Vec::new();
    for p in &urls.parts {
        let from = (p.n as usize - 1) * part;
        let to = (from + part).min(data.len());
        let etag = w.put_part(p, data[from..to].to_vec()).await;
        rest.push(CompletedPart { n: p.n, etag });
    }
    let mut all = first;
    all.extend(rest);
    let meta = w.svc.complete_upload(&cx, t.upload_id, all).await.unwrap();
    assert_eq!(meta.size_bytes, data.len() as u64);
    let url = w.svc.download_url(&cx, meta.id).await.unwrap();
    let (bytes, _) = w.fetch(&url.url).await;
    assert_eq!(sha_hex(&bytes), sha_hex(&data));
}
