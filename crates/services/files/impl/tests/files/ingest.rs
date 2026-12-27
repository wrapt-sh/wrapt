//! Server-side streaming ingest of media, the system purge and the sweep's ingest steps
//! (CC1b plan D5, G1): bounded-memory multipart, attempt-specific keys, durable attempts,
//! `ingested`, `purge` and the REST guard. The bytes are generated: a minimal MP4 `ftyp` box
//! followed by deterministic filler, never real media. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use serde_json::json;
use sqlx::Row;
use support::http::{Api, token};
use support::service::{World, pdf, sha_hex};
use support::sweeper::Sweeper;
use support::{ALICE, Entity, ROOT};
use uuid::Uuid;
use wrapt_files::{BucketSetup, FilesLimits};
use wrapt_files_api::{FileStatus, FilesError, IngestBody, IngestDraft, PurgeOutcome, Purpose};

const MIB: usize = 1024 * 1024;
const HOUR: i64 = 3600;

/// `ftyp isom` box followed by deterministic filler: sniffs as `video/mp4`.
fn media(len: usize) -> Vec<u8> {
    let mut v = vec![
        0x00, 0x00, 0x00, 0x18, 0x66, 0x74, 0x79, 0x70, 0x69, 0x73, 0x6f, 0x6d, 0x00, 0x00, 0x02,
        0x00, 0x69, 0x73, 0x6f, 0x6d, 0x69, 0x73, 0x6f, 0x32,
    ];
    let mut i = 0u32;
    while v.len() < len {
        v.push(u8::try_from(i % 251).unwrap());
        i = i.wrapping_add(7);
    }
    v.truncate(len);
    v
}

fn chunks(data: &[u8], size: usize) -> IngestBody {
    let parts: Vec<std::io::Result<Bytes>> = data
        .chunks(size)
        .map(|c| Ok(Bytes::copy_from_slice(c)))
        .collect();
    futures_util::stream::iter(parts).boxed()
}

fn body(data: &[u8]) -> IngestBody {
    chunks(data, 37)
}

/// A body that counts the chunks pulled from it.
fn counting(data: &[u8], size: usize, pulled: Arc<AtomicUsize>) -> IngestBody {
    let parts: Vec<Bytes> = data.chunks(size).map(Bytes::copy_from_slice).collect();
    futures_util::stream::iter(parts)
        .map(move |c| {
            pulled.fetch_add(1, Ordering::SeqCst);
            Ok(c)
        })
        .boxed()
}

/// A body that fails when polled at all.
fn untouchable() -> IngestBody {
    futures_util::stream::poll_fn(|_| -> std::task::Poll<Option<std::io::Result<Bytes>>> {
        panic!("the body must not be read")
    })
    .boxed()
}

/// Some bytes, then a body that never ends (a stalled download).
fn stalled(data: &[u8]) -> IngestBody {
    let head: Vec<std::io::Result<Bytes>> = data
        .chunks(50)
        .map(|c| Ok(Bytes::copy_from_slice(c)))
        .collect();
    futures_util::stream::iter(head)
        .chain(futures_util::stream::pending())
        .boxed()
}

fn draft(owner: &Entity, version: &str) -> IngestDraft {
    IngestDraft {
        owner: owner.reference.clone(),
        purpose: Purpose::Media,
        artefact: "raw".to_owned(),
        version: version.to_owned(),
        filename: "source.mp4".to_owned(),
        declared_size: None,
        max_bytes: 100 * MIB as u64,
        retention_class: Some("raw".to_owned()),
    }
}

fn media_bucket(w: &World) -> String {
    w.config.media_bucket()
}

async fn open_attempts(w: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM files.ingest_attempt WHERE state = 'open'")
        .fetch_one(w.pool())
        .await
        .unwrap()
}

async fn attempt_states(w: &World) -> Vec<String> {
    sqlx::query_scalar("SELECT state FROM files.ingest_attempt ORDER BY created_at, id")
        .fetch_all(w.pool())
        .await
        .unwrap()
}

async fn object_count(w: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM files.object WHERE purpose = 'media'")
        .fetch_one(w.pool())
        .await
        .unwrap()
}

// ------------------------------------------------------------------ the stream

#[tokio::test]
async fn ingest_streams_multipart_with_bounded_buffer() {
    let w = World::memory_with(|c| c.limits.part_size = 5 * MIB as u64).await;
    let owner = w.task().await;
    let data = media(11 * MIB);
    let meta = w
        .svc
        .ingest(
            &w.system_cx(),
            draft(&owner, "r1-g1"),
            chunks(&data, 64 * 1024),
        )
        .await
        .unwrap();
    let log = w.memory_store().part_log();
    let sizes: Vec<usize> = log.iter().map(|l| l.2).collect();
    assert_eq!(sizes, vec![5 * MIB, 5 * MIB, MIB], "{log:?}");
    assert_eq!(
        log.iter().map(|l| l.1).collect::<Vec<_>>(),
        vec![1, 2, 3],
        "part numbers from 1"
    );
    assert_eq!(meta.size_bytes, data.len() as u64);
    let stored = w
        .memory_store()
        .get_object(&media_bucket(&w), &w.key_of(meta.id).await)
        .unwrap();
    assert_eq!(stored, data);
    assert_eq!(w.memory_store().open_uploads(), 0);
}

#[tokio::test]
async fn ingest_records_sha256_size_and_type() {
    let w = World::memory().await;
    let owner = w.task().await;
    let data = media(5000);
    let meta = w
        .svc
        .ingest(&w.system_cx(), draft(&owner, "r1-g1"), body(&data))
        .await
        .unwrap();
    assert_eq!(meta.status, FileStatus::Ready);
    assert_eq!(meta.purpose, Purpose::Media);
    assert_eq!(meta.content_type, "video/mp4");
    assert_eq!(meta.size_bytes, 5000);
    assert_eq!(meta.sha256.as_deref(), Some(sha_hex(&data).as_str()));
    assert_eq!(meta.filename, "source.mp4");
    assert_eq!(meta.owner_ref, owner.reference.to_string());
    let row = sqlx::query(
        "SELECT retention_class, ingest_ref, bucket, ready_at IS NOT NULL AS ready \
         FROM files.object WHERE id = $1",
    )
    .bind(meta.id)
    .fetch_one(w.pool())
    .await
    .unwrap();
    assert_eq!(
        row.get::<Option<String>, _>("retention_class").as_deref(),
        Some("raw")
    );
    assert_eq!(
        row.get::<Option<String>, _>("ingest_ref").as_deref(),
        Some("raw/r1-g1/source.mp4")
    );
    assert_eq!(row.get::<String, _>("bucket"), media_bucket(&w));
    assert!(row.get::<bool, _>("ready"));
    w.drain().await;
    assert!(
        w.outbox("files.file.uploaded").await.is_empty(),
        "an ingest emits no uploaded event"
    );
}

#[tokio::test]
async fn ingest_rejects_non_media_bytes() {
    let w = World::memory().await;
    let owner = w.task().await;
    let err = w
        .svc
        .ingest(&w.system_cx(), draft(&owner, "r1-g1"), body(&pdf(5000)))
        .await
        .unwrap_err();
    assert_eq!(err, FilesError::UnsupportedMedia);
    assert!(
        w.memory_store().part_log().is_empty(),
        "no part of rejected bytes is uploaded"
    );
    assert_eq!(w.memory_store().open_uploads(), 0);
    assert_eq!(object_count(&w).await, 1, "the row stays for a retry");
    assert_eq!(attempt_states(&w).await, vec!["aborted"]);
}

#[tokio::test]
async fn ingest_aborts_over_max_bytes_without_reading_the_rest() {
    let w = World::memory().await;
    let owner = w.task().await;
    let pulled = Arc::new(AtomicUsize::new(0));
    let mut d = draft(&owner, "r1-g1");
    d.max_bytes = 1000;
    let err = w
        .svc
        .ingest(
            &w.system_cx(),
            d,
            counting(&media(100_000), 100, pulled.clone()),
        )
        .await
        .unwrap_err();
    assert_eq!(err, FilesError::TooLarge);
    assert!(
        pulled.load(Ordering::SeqCst) <= 12,
        "the rest of 1000 chunks was read: {}",
        pulled.load(Ordering::SeqCst)
    );
    assert_eq!(w.memory_store().open_uploads(), 0);

    // The declared size is a limit too.
    let pulled = Arc::new(AtomicUsize::new(0));
    let mut d = draft(&owner, "r2-g1");
    d.declared_size = Some(1000);
    let err = w
        .svc
        .ingest(
            &w.system_cx(),
            d,
            counting(&media(100_000), 100, pulled.clone()),
        )
        .await
        .unwrap_err();
    assert_eq!(err, FilesError::TooLarge);
    assert!(pulled.load(Ordering::SeqCst) <= 12);
}

#[tokio::test]
async fn ingest_fails_on_size_mismatch_and_aborts_multipart() {
    let w = World::memory().await;
    let owner = w.task().await;
    let mut d = draft(&owner, "r1-g1");
    d.declared_size = Some(5000);
    let err = w
        .svc
        .ingest(&w.system_cx(), d, body(&media(4000)))
        .await
        .unwrap_err();
    assert_eq!(err, FilesError::SizeMismatch);
    assert_eq!(
        w.memory_store().open_uploads(),
        0,
        "the multipart is aborted"
    );
    assert_eq!(attempt_states(&w).await, vec!["aborted"]);
    let ledger = w.ledger().await;
    assert_eq!(ledger.len(), 1, "{ledger:?}");
    assert!(
        ledger[0].key.contains("/raw/r1-g1/") && ledger[0].key.ends_with("/source.mp4"),
        "{}",
        ledger[0].key
    );
    let (_, status) = sqlx::query("SELECT key, status FROM files.object WHERE purpose = 'media'")
        .fetch_one(w.pool())
        .await
        .map(|r| (r.get::<String, _>("key"), r.get::<String, _>("status")))
        .unwrap();
    assert_eq!(status, "pending");
}

#[tokio::test]
async fn ingest_retry_reuses_pending_row() {
    let w = World::memory().await;
    let owner = w.task().await;
    let mut d = draft(&owner, "r1-g1");
    d.declared_size = Some(5000);
    w.svc
        .ingest(&w.system_cx(), d.clone(), body(&media(100)))
        .await
        .unwrap_err();
    let meta = w
        .svc
        .ingest(&w.system_cx(), d, body(&media(5000)))
        .await
        .unwrap();
    assert_eq!(object_count(&w).await, 1, "one row for one identity");
    assert_eq!(meta.size_bytes, 5000);
    assert_eq!(attempt_states(&w).await, vec!["aborted", "published"]);
}

#[tokio::test]
async fn ingest_ready_row_returned_without_rewrite() {
    let w = World::memory().await;
    let owner = w.task().await;
    let first = w
        .svc
        .ingest(&w.system_cx(), draft(&owner, "r1-g1"), body(&media(3000)))
        .await
        .unwrap();
    let parts = w.memory_store().part_log().len();
    let again = w
        .svc
        .ingest(&w.system_cx(), draft(&owner, "r1-g1"), untouchable())
        .await
        .unwrap();
    assert_eq!(again, first);
    assert_eq!(w.memory_store().part_log().len(), parts);
    assert_eq!(attempt_states(&w).await, vec!["published"]);
}

#[tokio::test]
async fn ingest_refuses_non_system_principal() {
    let w = World::memory().await;
    let owner = w.task().await;
    for who in [ALICE, ROOT] {
        assert_eq!(
            w.svc
                .ingest(&w.cx(who), draft(&owner, "r1-g1"), body(&media(3000)))
                .await
                .unwrap_err(),
            FilesError::Forbidden
        );
    }
    assert_eq!(
        w.svc
            .ingested(&w.cx(ALICE), &owner.reference, "raw/r1-g1/source.mp4")
            .await
            .unwrap_err(),
        FilesError::Forbidden
    );
    assert_eq!(
        w.svc.purge(&w.cx(ROOT), Uuid::now_v7()).await.unwrap_err(),
        FilesError::Forbidden
    );
    assert_eq!(object_count(&w).await, 0);
}

#[tokio::test]
async fn ingest_rejects_other_purposes_and_unsafe_segments() {
    let w = World::memory().await;
    let owner = w.task().await;
    let mut d = draft(&owner, "r1-g1");
    d.purpose = Purpose::Attachment;
    assert!(matches!(
        w.svc.ingest(&w.system_cx(), d, body(&media(300))).await,
        Err(FilesError::Invalid(_))
    ));
    for bad in ["../x", "a/b", "UPPER", "", "a..b", "sp ace"] {
        let mut d = draft(&owner, "v1");
        d.version = bad.to_owned();
        assert!(
            matches!(
                w.svc.ingest(&w.system_cx(), d, body(&media(300))).await,
                Err(FilesError::Invalid(_))
            ),
            "{bad:?}"
        );
    }
    assert_eq!(object_count(&w).await, 0);
}

#[tokio::test]
async fn ingest_key_follows_adr_0041_layout() {
    let w = World::memory().await;
    let owner = w.task().await;
    let meta = w
        .svc
        .ingest(&w.system_cx(), draft(&owner, "r1-g1"), body(&media(3000)))
        .await
        .unwrap();
    let key = w.key_of(meta.id).await;
    let prefix = format!("tasks/task/{}/raw/r1-g1/", owner.id);
    assert!(key.starts_with(&prefix), "{key}");
    let rest = key.strip_prefix(&prefix).unwrap();
    let (attempt, name) = rest.split_once('/').unwrap();
    assert!(Uuid::parse_str(attempt).is_ok(), "{key}");
    assert_eq!(name, "source.mp4");
    assert!(
        w.memory_store()
            .get_object(&media_bucket(&w), &key)
            .is_some()
    );
    assert!(
        w.memory_store().keys(&w.bucket).is_empty(),
        "nothing lands in the files bucket"
    );
    let attempt_key: String = sqlx::query_scalar("SELECT key FROM files.ingest_attempt")
        .fetch_one(w.pool())
        .await
        .unwrap();
    assert_eq!(attempt_key, key);
}

// ------------------------------------------------------------------ attempts and the sweep

#[tokio::test]
async fn failed_attempt_cleanup_never_deletes_successful_retry() {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let owner = w.task().await;
    let mut d = draft(&owner, "r1-g1");
    d.declared_size = Some(3000);
    w.svc
        .ingest(&w.system_cx(), d.clone(), body(&media(2000)))
        .await
        .unwrap_err();
    let failed_key = w.ledger().await[0].key.clone();
    let meta = w
        .svc
        .ingest(&w.system_cx(), d, body(&media(3000)))
        .await
        .unwrap();
    let good_key = w.key_of(meta.id).await;
    assert_ne!(failed_key, good_key, "attempts never share a key");
    sweeper.run(&w).await;
    assert!(w.ledger().await.is_empty(), "the ledger drained");
    let bucket = media_bucket(&w);
    assert!(
        w.memory_store().get_object(&bucket, &good_key).is_some(),
        "the successful retry's object is intact"
    );
    assert!(w.memory_store().get_object(&bucket, &failed_key).is_none());
    assert_eq!(w.get_status(meta.id).await, "ready");
}

#[tokio::test]
async fn stale_open_attempt_is_aborted_by_sweep() {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let owner = w.task().await;
    let svc = w.svc.clone();
    let cx = w.system_cx();
    let d = draft(&owner, "r1-g1");
    let stalled_ingest = svc.ingest(&cx, d, stalled(&media(300)));
    let outcome = tokio::time::timeout(Duration::from_millis(300), stalled_ingest).await;
    assert!(outcome.is_err(), "the ingest stalled and was dropped");
    assert_eq!(open_attempts(&w).await, 1);
    assert_eq!(w.memory_store().open_uploads(), 1);

    // Not stale yet: a sweep leaves it.
    w.advance(HOUR);
    sweeper.run(&w).await;
    assert_eq!(open_attempts(&w).await, 1);
    assert_eq!(w.memory_store().open_uploads(), 1);

    // Past the ttl (6 h): aborted, its key in the ledger and drained.
    w.advance(6 * HOUR);
    sweeper.run(&w).await;
    assert_eq!(open_attempts(&w).await, 0);
    assert_eq!(attempt_states(&w).await, vec!["aborted"]);
    assert_eq!(w.memory_store().open_uploads(), 0);
    assert!(w.ledger().await.is_empty());
}

#[tokio::test]
async fn cancelled_ingest_then_retry_succeeds_and_sweep_aborts_stale_upload() {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let owner = w.task().await;
    let d = draft(&owner, "r1-g1");
    let cancelled = tokio::time::timeout(
        Duration::from_millis(300),
        w.svc
            .ingest(&w.system_cx(), d.clone(), stalled(&media(300))),
    )
    .await;
    assert!(cancelled.is_err());
    assert_eq!(w.memory_store().open_uploads(), 1);

    let meta = w
        .svc
        .ingest(&w.system_cx(), d, body(&media(3000)))
        .await
        .unwrap();
    assert_eq!(meta.status, FileStatus::Ready);
    assert_eq!(attempt_states(&w).await, vec!["aborted", "published"]);
    assert_eq!(
        w.memory_store().open_uploads(),
        0,
        "the retry aborted the stale upload"
    );

    w.advance(7 * HOUR);
    sweeper.run(&w).await;
    assert!(w.ledger().await.is_empty());
    assert_eq!(w.get_status(meta.id).await, "ready");
    assert!(
        w.memory_store()
            .get_object(&media_bucket(&w), &w.key_of(meta.id).await)
            .is_some()
    );
}

#[tokio::test]
async fn pending_media_row_without_open_attempt_expires() {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let owner = w.task().await;
    let mut d = draft(&owner, "r1-g1");
    d.declared_size = Some(5000);
    w.svc
        .ingest(&w.system_cx(), d.clone(), body(&media(100)))
        .await
        .unwrap_err();
    let id: Uuid = sqlx::query_scalar("SELECT id FROM files.object WHERE purpose = 'media'")
        .fetch_one(w.pool())
        .await
        .unwrap();
    w.advance(23 * HOUR);
    sweeper.run(&w).await;
    assert_eq!(w.get_status(id).await, "pending", "not yet 24 h");
    w.advance(2 * HOUR);
    sweeper.run(&w).await;
    assert_eq!(w.get_status(id).await, "deleted");

    // The identity is free again: a new ingest makes a new row.
    let again = w
        .svc
        .ingest(&w.system_cx(), draft(&owner, "r1-g1"), body(&media(5000)))
        .await;
    assert!(again.is_ok(), "{again:?}");
}

// ------------------------------------------------------------------ identity

#[tokio::test]
async fn ingested_finds_ready_row_by_identity() {
    let w = World::memory().await;
    let owner = w.task().await;
    let cx = w.system_cx();
    let ident = "raw/r1-g1/source.mp4";
    assert_eq!(
        w.svc.ingested(&cx, &owner.reference, ident).await.unwrap(),
        None
    );
    let mut d = draft(&owner, "r1-g1");
    d.declared_size = Some(5000);
    w.svc
        .ingest(&cx, d.clone(), body(&media(10)))
        .await
        .unwrap_err();
    assert_eq!(
        w.svc.ingested(&cx, &owner.reference, ident).await.unwrap(),
        None,
        "a pending row is not an ingested file"
    );
    let meta = w.svc.ingest(&cx, d, body(&media(5000))).await.unwrap();
    assert_eq!(
        w.svc.ingested(&cx, &owner.reference, ident).await.unwrap(),
        Some(meta)
    );
    assert_eq!(
        w.svc
            .ingested(&cx, &owner.reference, "raw/r1-g2/source.mp4")
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn new_generation_is_a_new_identity() {
    let w = World::memory().await;
    let owner = w.task().await;
    let cx = w.system_cx();
    let g1 = w
        .svc
        .ingest(&cx, draft(&owner, "r1-g1"), body(&media(3000)))
        .await
        .unwrap();
    let g2 = w
        .svc
        .ingest(&cx, draft(&owner, "r1-g2"), body(&media(4000)))
        .await
        .unwrap();
    assert_ne!(g1.id, g2.id);
    assert_eq!(g2.size_bytes, 4000);
    // A purged generation's tombstone does not block a fresh ingest of the same identity.
    assert_eq!(w.svc.purge(&cx, g1.id).await.unwrap(), PurgeOutcome::Purged);
    let g1_again = w
        .svc
        .ingest(&cx, draft(&owner, "r1-g1"), body(&media(3500)))
        .await
        .unwrap();
    assert_ne!(g1_again.id, g1.id);
    assert_eq!(g1_again.size_bytes, 3500);
}

// ------------------------------------------------------------------ purge

#[tokio::test]
async fn purge_moves_keys_to_cleanup_and_sweep_deletes() {
    let w = World::memory().await;
    let sweeper = Sweeper::new(&w).await;
    let owner = w.task().await;
    let cx = w.system_cx();
    let meta = w
        .svc
        .ingest(&cx, draft(&owner, "r1-g1"), body(&media(3000)))
        .await
        .unwrap();
    let key = w.key_of(meta.id).await;
    let bucket = media_bucket(&w);
    assert_eq!(
        w.svc.purge(&cx, meta.id).await.unwrap(),
        PurgeOutcome::Purged
    );
    let row = sqlx::query(
        "SELECT status, purge_claimed_at IS NOT NULL AS claimed FROM files.object WHERE id = $1",
    )
    .bind(meta.id)
    .fetch_one(w.pool())
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("status"), "deleted");
    assert!(row.get::<bool, _>("claimed"));
    let ledger = w.ledger().await;
    assert_eq!(ledger.len(), 1, "{ledger:?}");
    assert_eq!(ledger[0].key, key);
    assert_eq!(ledger[0].reason, "deleted");
    assert!(ledger[0].not_before <= w.now(), "due at once");

    sweeper.run(&w).await;
    assert!(w.memory_store().get_object(&bucket, &key).is_none());
    assert_eq!(w.memory_store().version_count(&bucket, &key), 0);
    assert!(w.ledger().await.is_empty());
    let purged: bool =
        sqlx::query_scalar("SELECT purged_at IS NOT NULL FROM files.object WHERE id = $1")
            .bind(meta.id)
            .fetch_one(w.pool())
            .await
            .unwrap();
    assert!(purged);
    // Idempotent.
    assert_eq!(
        w.svc.purge(&cx, meta.id).await.unwrap(),
        PurgeOutcome::Purged
    );
    assert_eq!(
        w.svc.purge(&cx, Uuid::now_v7()).await.unwrap_err(),
        FilesError::NotFound
    );
}

#[tokio::test]
async fn purge_of_held_file_answers_held() {
    let w = World::memory().await;
    let owner = w.task().await;
    let cx = w.system_cx();
    let meta = w
        .svc
        .ingest(&cx, draft(&owner, "r1-g1"), body(&media(3000)))
        .await
        .unwrap();
    w.svc
        .set_legal_hold(&w.cx(ROOT), meta.id, true)
        .await
        .unwrap();
    assert_eq!(w.svc.purge(&cx, meta.id).await.unwrap(), PurgeOutcome::Held);
    assert_eq!(w.get_status(meta.id).await, "ready");
    assert!(w.ledger().await.is_empty());
}

// ------------------------------------------------------------------ REST and buckets

#[tokio::test]
async fn files_rest_hides_media_files() {
    let w = World::memory().await;
    let api = Api::new(&w);
    let owner = w.task().await;
    let meta = w
        .svc
        .ingest(&w.system_cx(), draft(&owner, "r1-g1"), body(&media(3000)))
        .await
        .unwrap();
    let id = meta.id.to_string();
    assert_eq!(api.file(&token(ALICE), &id).await.status, 404);
    assert_eq!(api.content(&token(ALICE), &id).await.status, 404);
    assert_eq!(api.delete(&token(ALICE), &id).await.status, 404);
    assert_eq!(api.file(&token(ROOT), &id).await.status, 404);
    assert_eq!(
        w.get_status(meta.id).await,
        "ready",
        "DELETE changed nothing"
    );
    assert!(
        w.svc
            .list_for_owner(&w.cx(ALICE), &owner.reference)
            .await
            .unwrap()
            .is_empty(),
        "the attachment list does not show media"
    );

    // Uploads with the media purpose are refused over REST.
    let r = api
        .register(
            &token(ALICE),
            &[],
            json!({
                "filename": "x.mp4", "content_type": "video/mp4", "size": 100,
                "purpose": "media", "owner_ref": owner.reference.to_string(),
            }),
        )
        .await;
    assert!(
        r.status == 400 || r.status == 422,
        "{} {}",
        r.status,
        r.body
    );
}

#[tokio::test]
async fn media_bucket_created_in_development() {
    let w = World::memory().await;
    let setup = BucketSetup {
        cors_origin: "http://app.example".to_owned(),
        abort_incomplete_after_days: 7,
        staging_expire_after_days: 1,
    };
    wrapt_files::ensure_buckets(w.store.as_ref(), &w.config, &setup)
        .await
        .unwrap();
    let files = w.memory_store().bucket_setup("mem-files").unwrap();
    assert_eq!(files.abort_incomplete_after_days, 7);
    let media = w.memory_store().bucket_setup("mem-media").unwrap();
    assert_eq!(
        media.abort_incomplete_after_days, 1,
        "incomplete media uploads are aborted after one day"
    );
    assert_eq!(w.config.media_bucket(), "mem-media");
    let _ = FilesLimits::default();
}

#[tokio::test]
async fn ingest_streams_into_garage() {
    let Some(w) = World::garage().await else {
        return;
    };
    let owner = w.task().await;
    let data = media(11 * MIB);
    let meta = w
        .svc
        .ingest(
            &w.system_cx(),
            draft(&owner, "r1-g1"),
            chunks(&data, 64 * 1024),
        )
        .await
        .unwrap();
    assert_eq!(meta.size_bytes, data.len() as u64);
    assert_eq!(meta.sha256.as_deref(), Some(sha_hex(&data).as_str()));
    let key = w.key_of(meta.id).await;
    let head = w
        .store
        .head(&media_bucket(&w), &key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(head.size, data.len() as u64);
}
