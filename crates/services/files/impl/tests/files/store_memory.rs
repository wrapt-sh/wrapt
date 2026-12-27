//! `MemoryStore`: versioning, hooks and failing deletes (the erasure and concurrency tests of
//! later steps rely on them).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use wrapt_core::Timestamp;
use wrapt_files::testing::{HookPoint, MemoryStore};
use wrapt_files::{BucketSetup, ObjectStore, StoreError};
use wrapt_files_api::CompletedPart;

fn now() -> Timestamp {
    "2026-10-24T12:00:00Z".parse().unwrap()
}

const B: &str = "bucket";

#[tokio::test]
async fn versioned_store_removes_three_versions_and_a_delete_marker() {
    let store = MemoryStore::versioned();
    store.put_object(B, "k", b"one".to_vec());
    store.put_object(B, "k", b"two".to_vec());
    store.put_object(B, "k", b"three".to_vec());
    store.put_object(B, "other", b"keep".to_vec());
    store.delete_object(B, "k"); // a delete marker on top
    assert_eq!(store.version_count(B, "k"), 4);
    assert!(
        store.head(B, "k").await.unwrap().is_none(),
        "the marker hides the key"
    );
    assert_eq!(
        store.list_keys(B, "").await.unwrap(),
        vec!["k", "other"],
        "versions still count"
    );

    assert_eq!(store.delete_all_versions(B, "k").await.unwrap(), 4);
    assert_eq!(store.version_count(B, "k"), 0);
    assert_eq!(store.list_keys(B, "").await.unwrap(), vec!["other"]);
    assert_eq!(store.version_count(B, "other"), 1);
    assert_eq!(
        store.delete_all_versions(B, "k").await.unwrap(),
        0,
        "idempotent"
    );
}

#[tokio::test]
async fn unversioned_store_keeps_one_version() {
    let store = MemoryStore::new();
    store.put_object(B, "k", b"one".to_vec());
    store.put_object(B, "k", b"two".to_vec());
    assert_eq!(store.version_count(B, "k"), 1);
    assert_eq!(store.get_object(B, "k").unwrap(), b"two");
    assert_eq!(store.delete_all_versions(B, "k").await.unwrap(), 1);
    assert_eq!(store.delete_all_versions(B, "k").await.unwrap(), 0);
}

#[tokio::test]
async fn presigned_urls_head_copy_read_and_hash_behave_like_s3() {
    let store = MemoryStore::new();
    let url = store
        .presign_put(B, "incoming/a", Duration::from_secs(3600), now())
        .await
        .unwrap();
    assert!(
        url.contains("incoming/a") && url.contains("X-Amz-Expires=3600"),
        "{url}"
    );
    assert!(url.contains("X-Amz-Date=20261024T120000Z"), "{url}");
    let get = store
        .presign_get(
            B,
            "incoming/a",
            Duration::from_secs(300),
            now(),
            "text/plain",
            "inline",
        )
        .await
        .unwrap();
    assert!(get.contains("X-Amz-Expires=300"), "{get}");

    store.put_object(B, "incoming/a", b"hello".to_vec());
    let head = store.head(B, "incoming/a").await.unwrap().unwrap();
    assert_eq!(head.size, 5);
    assert_eq!(
        store.read_range(B, "incoming/a", 1..3).await.unwrap(),
        b"el"
    );
    assert_eq!(
        store.read_range(B, "incoming/a", 3..99).await.unwrap(),
        b"lo"
    );

    store
        .copy(B, "incoming/a", "final/a", &head.etag)
        .await
        .unwrap();
    assert_eq!(store.get_object(B, "final/a").unwrap(), b"hello");
    store.put_object(B, "incoming/a", b"changed".to_vec());
    assert_eq!(
        store
            .copy(B, "incoming/a", "final/b", &head.etag)
            .await
            .unwrap_err(),
        StoreError::PreconditionFailed
    );
    assert_eq!(
        store
            .copy(B, "nope", "final/c", &head.etag)
            .await
            .unwrap_err(),
        StoreError::NotFound
    );
    assert_eq!(store.sha256(B, "final/a").await.unwrap().len(), 32);
}

#[tokio::test]
async fn multipart_flow_matches_the_trait_contract() {
    let store = MemoryStore::new();
    let id = store.create_multipart(B, "mp").await.unwrap();
    assert!(store.list_parts(B, "mp", &id).await.unwrap().is_empty());
    let e1 = store.put_part(B, "mp", &id, 1, vec![1; 10]).unwrap();
    let e2 = store.put_part(B, "mp", &id, 2, vec![2; 3]).unwrap();
    let parts = store.list_parts(B, "mp", &id).await.unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!(
        (parts[0].n, parts[0].size, parts[0].etag.clone()),
        (1, 10, e1.clone())
    );
    store
        .complete_multipart(
            B,
            "mp",
            &id,
            &[
                CompletedPart { n: 1, etag: e1 },
                CompletedPart {
                    n: 2,
                    etag: e2.clone(),
                },
            ],
        )
        .await
        .unwrap();
    assert_eq!(store.head(B, "mp").await.unwrap().unwrap().size, 13);
    assert_eq!(
        store.list_parts(B, "mp", &id).await.unwrap_err(),
        StoreError::NoSuchUpload
    );
    assert_eq!(
        store
            .complete_multipart(B, "mp", &id, &[CompletedPart { n: 2, etag: e2 }])
            .await
            .unwrap_err(),
        StoreError::NoSuchUpload
    );

    // a wrong ETag is refused and keeps the upload alive
    let id2 = store.create_multipart(B, "mp2").await.unwrap();
    store.put_part(B, "mp2", &id2, 1, vec![1; 4]).unwrap();
    let err = store
        .complete_multipart(
            B,
            "mp2",
            &id2,
            &[CompletedPart {
                n: 1,
                etag: "\"bad\"".into(),
            }],
        )
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Other(_)), "{err:?}");
    assert_eq!(store.list_parts(B, "mp2", &id2).await.unwrap().len(), 1);

    store.abort_multipart(B, "mp2", &id2).await.unwrap();
    store.abort_multipart(B, "mp2", &id2).await.unwrap();
    assert_eq!(
        store.list_parts(B, "mp2", &id2).await.unwrap_err(),
        StoreError::NoSuchUpload
    );
}

#[tokio::test]
async fn a_part_can_land_after_an_abort_when_asked() {
    let store = MemoryStore::new();
    let id = store.create_multipart(B, "mp").await.unwrap();
    store.abort_multipart(B, "mp", &id).await.unwrap();
    assert!(
        store.put_part(B, "mp", &id, 1, vec![1]).is_err(),
        "refused by default"
    );
    store.allow_part_after_abort();
    store.put_part(B, "mp", &id, 1, vec![1; 5]).unwrap();
    assert_eq!(
        store.list_parts(B, "mp", &id).await.unwrap().len(),
        1,
        "the upload is back"
    );
    store.abort_multipart(B, "mp", &id).await.unwrap();
    assert_eq!(
        store.list_parts(B, "mp", &id).await.unwrap_err(),
        StoreError::NoSuchUpload
    );
    assert!(
        store.put_part(B, "mp", &id, 1, vec![1]).is_err(),
        "only once"
    );
}

#[tokio::test]
async fn the_copy_hook_runs_after_the_source_was_read_and_before_the_destination_is_written() {
    let store = Arc::new(MemoryStore::new());
    store.put_object(B, "src", b"original".to_vec());
    let etag = store.head(B, "src").await.unwrap().unwrap().etag;
    let seen = Arc::new(Mutex::new(Vec::new()));
    {
        let (hooked, seen) = (store.clone(), seen.clone());
        store.on(HookPoint::CopyAfterRead, move |bucket, key| {
            let (hooked, seen) = (hooked.clone(), seen.clone());
            let (bucket, key) = (bucket.to_owned(), key.to_owned());
            Box::pin(async move {
                seen.lock()
                    .unwrap()
                    .push((bucket, key, hooked.get_object(B, "dst")));
                // the client rewrites the source right after the copy read it
                hooked.put_object(B, "src", b"rewritten".to_vec());
            })
        });
    }
    store.copy(B, "src", "dst", &etag).await.unwrap();
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        &[(B.to_owned(), "src".to_owned(), None)],
        "the destination did not exist yet when the hook ran"
    );
    assert_eq!(
        store.get_object(B, "dst").unwrap(),
        b"original",
        "the copy kept what it read"
    );
    assert_eq!(store.get_object(B, "src").unwrap(), b"rewritten");
}

#[tokio::test]
async fn the_head_hook_runs_after_head_computed_its_answer() {
    let store = Arc::new(MemoryStore::new());
    store.put_object(B, "k", b"abc".to_vec());
    let hooked = store.clone();
    store.on(HookPoint::HeadAfter, move |_, key| {
        let hooked = hooked.clone();
        let key = key.to_owned();
        Box::pin(async move { hooked.put_object(B, &key, b"longer than before".to_vec()) })
    });
    let head = store.head(B, "k").await.unwrap().unwrap();
    assert_eq!(
        head.size, 3,
        "head answered before the hook changed the object"
    );
    assert_eq!(store.get_object(B, "k").unwrap().len(), 18);
    store.clear_hooks();
    assert_eq!(store.head(B, "k").await.unwrap().unwrap().size, 18);
}

#[tokio::test]
async fn failing_deletes_return_an_error_and_keep_the_data() {
    let store = MemoryStore::versioned();
    store.put_object(B, "k", b"x".to_vec());
    store.fail_deletes(true);
    assert!(matches!(
        store.delete_all_versions(B, "k").await.unwrap_err(),
        StoreError::Unavailable(_)
    ));
    assert_eq!(store.version_count(B, "k"), 1);
    store.fail_deletes(false);
    assert_eq!(store.delete_all_versions(B, "k").await.unwrap(), 1);
}

#[tokio::test]
async fn ensure_bucket_records_the_setup() {
    let store = MemoryStore::new();
    let setup = BucketSetup {
        cors_origin: "http://app.example".into(),
        abort_incomplete_after_days: 7,
        staging_expire_after_days: 1,
    };
    store.ensure_bucket(B, &setup).await.unwrap();
    store.ensure_bucket(B, &setup).await.unwrap();
    assert_eq!(store.bucket_setup(B), Some(setup));
    assert_eq!(store.bucket_setup("other"), None);
}

#[tokio::test]
async fn direct_put_round_trips_and_preserves_versioning() {
    let store = MemoryStore::versioned();
    ObjectStore::put_object(
        &store,
        B,
        "calls/one.json",
        "application/json",
        b"{}".to_vec(),
    )
    .await
    .unwrap();
    assert_eq!(store.get_object(B, "calls/one.json").unwrap(), b"{}");
    ObjectStore::put_object(
        &store,
        B,
        "calls/one.json",
        "application/json",
        b"[]".to_vec(),
    )
    .await
    .unwrap();
    assert_eq!(store.get_object(B, "calls/one.json").unwrap(), b"[]");
    assert_eq!(store.version_count(B, "calls/one.json"), 2);
}

#[tokio::test]
async fn expiring_bucket_records_retention_without_attachment_cors() {
    let store = MemoryStore::new();
    for _ in 0..2 {
        store.ensure_expiring_bucket("logs", 30).await.unwrap();
    }
    assert_eq!(store.bucket_expiry_days("logs"), Some(30));
    assert_eq!(store.bucket_setup("logs"), None);
    assert_eq!(store.bucket_expiry_days("other"), None);
    for days in [0, u32::MAX] {
        assert!(store.ensure_expiring_bucket("invalid", days).await.is_err());
    }
    assert_eq!(store.bucket_expiry_days("invalid"), None);
}

#[tokio::test]
async fn unavailable_store_refuses_direct_put_and_log_bucket_setup() {
    let store = wrapt_files::UnavailableStore;
    assert!(matches!(
        store
            .put_object("logs", "k", "application/json", vec![])
            .await,
        Err(StoreError::Unavailable(_))
    ));
    assert!(matches!(
        store.ensure_expiring_bucket("logs", 30).await,
        Err(StoreError::Unavailable(_))
    ));
}

#[tokio::test]
async fn put_with_cache_control_records_it_and_a_plain_put_clears_it() {
    let store = MemoryStore::new();
    store
        .put_object_with_cache_control(
            B,
            "flags/v1/a.json",
            "application/json",
            "max-age=30",
            b"{}".to_vec(),
        )
        .await
        .unwrap();
    assert_eq!(store.get_object(B, "flags/v1/a.json").unwrap(), b"{}");
    assert_eq!(
        store.cache_control(B, "flags/v1/a.json").as_deref(),
        Some("max-age=30")
    );
    assert_eq!(store.cache_control(B, "other"), None);
    ObjectStore::put_object(
        &store,
        B,
        "flags/v1/a.json",
        "application/json",
        b"[]".to_vec(),
    )
    .await
    .unwrap();
    assert_eq!(store.cache_control(B, "flags/v1/a.json"), None);
}

#[tokio::test]
async fn the_unavailable_store_refuses_a_put_with_cache_control() {
    let store = wrapt_files::UnavailableStore;
    let err = store
        .put_object_with_cache_control(B, "k", "application/json", "no-store", Vec::new())
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Unavailable(_)), "{err:?}");
}

async fn collect(stream: wrapt_files::ObjectStream) -> Vec<u8> {
    use futures_util::TryStreamExt;
    let chunks: Vec<bytes::Bytes> = stream.body.try_collect().await.unwrap();
    chunks.concat()
}

#[tokio::test]
async fn get_stream_reads_the_whole_object_or_a_range_in_chunks() {
    let store = MemoryStore::versioned();
    let data: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
    store.put_object(B, "k", data.clone());

    let whole = store.get_stream(B, "k", None).await.unwrap();
    assert_eq!(whole.total, 20_000);
    assert_eq!(collect(whole).await, data);

    // Ranges are end-exclusive and report the size of the whole object.
    let part = store.get_stream(B, "k", Some(10..8_200)).await.unwrap();
    assert_eq!(part.total, 20_000);
    assert_eq!(collect(part).await, data[10..8_200]);
    // Clamped to the object.
    let tail = store
        .get_stream(B, "k", Some(19_990..30_000))
        .await
        .unwrap();
    assert_eq!(collect(tail).await, data[19_990..]);

    assert_eq!(
        store.get_stream(B, "missing", None).await.unwrap_err(),
        StoreError::NotFound
    );
    store.delete_object(B, "k");
    assert_eq!(
        store.get_stream(B, "k", None).await.unwrap_err(),
        StoreError::NotFound,
        "a delete marker hides the key"
    );
}

#[tokio::test]
async fn delete_key_or_prefix_removes_a_key_or_everything_under_a_prefix() {
    let store = MemoryStore::versioned();
    for key in ["p/a/1", "p/a/2", "p/b", "p2/x", "q"] {
        store.put_object(B, key, b"one".to_vec());
        store.put_object(B, key, b"two".to_vec());
    }
    // A key without a trailing slash is one key.
    assert_eq!(
        wrapt_files::store::delete_key_or_prefix(&store, B, "q")
            .await
            .unwrap(),
        2
    );
    // A prefix is every key under it, every version, and nothing that merely starts the same.
    assert_eq!(
        wrapt_files::store::delete_key_or_prefix(&store, B, "p/")
            .await
            .unwrap(),
        6
    );
    assert_eq!(store.list_keys(B, "").await.unwrap(), vec!["p2/x"]);
    assert_eq!(
        wrapt_files::store::delete_key_or_prefix(&store, B, "p/")
            .await
            .unwrap(),
        0
    );
}
