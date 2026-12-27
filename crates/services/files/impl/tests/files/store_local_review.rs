//! Regression tests for the OS3c review findings (B1 durability, M1 delete, M2 multipart parts,
//! M3 and M4 sweep). Everything here is fictional.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt as _;
use sha2::{Digest, Sha256};
use wrapt_core::time::{Clock, SystemClock};
use wrapt_files::testing::LocalStoreFixture;
use wrapt_files::{BucketSetup, ObjectStore, StoreError};
use wrapt_files_api::CompletedPart;

fn hash(key: &str) -> String {
    Sha256::digest(key.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn object_dir(fx: &LocalStoreFixture, key: &str) -> PathBuf {
    fx.store
        .root()
        .join(&fx.bucket)
        .join("objects")
        .join(&hash(key)[..2])
}

fn names(dir: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut v: Vec<String> = rd
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn backdate(path: &Path, days: u64) {
    let secs = u64::try_from(SystemClock.now().as_jiff().as_second()).unwrap();
    let when = std::time::UNIX_EPOCH + Duration::from_secs(secs - days * 86_400 - 60);
    std::fs::File::open(path)
        .unwrap()
        .set_modified(when)
        .unwrap();
}

fn setup() -> BucketSetup {
    BucketSetup {
        cors_origin: "http://app.example".to_owned(),
        abort_incomplete_after_days: 7,
        staging_expire_after_days: 1,
    }
}

async fn read(store: &dyn ObjectStore, bucket: &str, key: &str) -> Vec<u8> {
    let mut s = store.get_stream(bucket, key, None).await.unwrap();
    let mut out = Vec::new();
    while let Some(c) = s.body.next().await {
        out.extend_from_slice(&c.unwrap());
    }
    out
}

fn etag_of(bytes: &[u8]) -> String {
    let h: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("\"{}\"", &h[..32])
}

// ---- B1 ----

#[tokio::test]
async fn a_failed_directory_sync_fails_the_put_and_a_retry_succeeds() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    fx.store.faults().set_fail_sync(true);
    assert!(
        s.put_object(b, "k", "text/plain", b"v".to_vec())
            .await
            .is_err()
    );
    fx.store.faults().set_fail_sync(false);
    s.put_object(b, "k", "text/plain", b"v".to_vec())
        .await
        .unwrap();
    assert_eq!(read(s, b, "k").await, b"v");
}

#[tokio::test]
async fn a_new_hash_directory_is_made_durable_through_its_parents() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    s.put_object(b, "k", "text/plain", b"v".to_vec())
        .await
        .unwrap();
    let synced = fx.store.faults().synced();
    let bdir = fx.store.root().join(b);
    let h2 = object_dir(&fx, "k");
    for want in [
        fx.store.root().to_path_buf(),
        bdir.clone(),
        bdir.join("objects"),
        h2,
    ] {
        assert!(synced.contains(&want), "{want:?} not synced in {synced:?}");
    }
}

// ---- M1 ----

#[tokio::test]
async fn a_failed_byte_removal_keeps_the_delete_retryable() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    s.put_object(b, "gone", "text/plain", b"v".to_vec())
        .await
        .unwrap();
    fx.store.faults().set_fail_remove(true);
    assert!(s.delete_all_versions(b, "gone").await.is_err());
    // The object is absent to readers while the removal is pending.
    assert!(s.head(b, "gone").await.unwrap().is_none());
    assert!(s.list_keys(b, "").await.unwrap().is_empty());
    assert_eq!(
        s.get_stream(b, "gone", None).await.unwrap_err(),
        StoreError::NotFound
    );
    // A retry while it still fails is still an error, never Ok(0).
    assert!(s.delete_all_versions(b, "gone").await.is_err());
    fx.store.faults().set_fail_remove(false);
    assert_eq!(s.delete_all_versions(b, "gone").await.unwrap(), 1);
    assert!(names(&object_dir(&fx, "gone")).is_empty());
    assert_eq!(s.delete_all_versions(b, "gone").await.unwrap(), 0);
}

#[tokio::test]
async fn the_sweep_finishes_a_pending_delete_properly() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    s.put_object(b, "gone", "text/plain", b"v".to_vec())
        .await
        .unwrap();
    fx.store.faults().set_fail_remove(true);
    assert!(s.delete_all_versions(b, "gone").await.is_err());
    fx.store.faults().set_fail_remove(false);
    let dir = object_dir(&fx, "gone");
    for n in names(&dir) {
        backdate(&dir.join(n), 2);
    }
    fx.store.sweep(SystemClock.now()).await.unwrap();
    assert!(names(&dir).is_empty(), "{:?}", names(&dir));
}

// ---- M2 ----

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_uploads_of_one_part_never_assemble_a_mix() {
    let fx = LocalStoreFixture::new();
    let b = fx.bucket.clone();
    for round in 0..50 {
        let id = fx.store.create_multipart(&b, "m").await.unwrap();
        let mut tasks = Vec::new();
        for t in 0..8u8 {
            let store = fx.store.clone();
            let (b, id) = (b.clone(), id.clone());
            let bytes = vec![t + 1; 64 * 1024 + usize::from(t) * 7 + round];
            tasks.push(tokio::spawn(async move {
                let etag = store
                    .upload_part(&b, "m", &id, 1, Bytes::from(bytes.clone()))
                    .await
                    .unwrap();
                (etag, bytes)
            }));
        }
        let mut uploaded = Vec::new();
        for t in tasks {
            uploaded.push(t.await.unwrap());
        }
        let mut done = false;
        for (etag, _) in &uploaded {
            let res = fx
                .store
                .complete_multipart(
                    &b,
                    "m",
                    &id,
                    &[CompletedPart {
                        n: 1,
                        etag: etag.clone(),
                    }],
                )
                .await;
            match res {
                Ok(()) => {
                    let got = read(fx.store.as_ref(), &b, "m").await;
                    assert_eq!(etag_of(&got), *etag, "round {round}: a mix was assembled");
                    done = true;
                    break;
                }
                Err(StoreError::Other(m)) => assert!(m.starts_with("invalid "), "{m}"),
                Err(e) => panic!("{e:?}"),
            }
        }
        assert!(done, "round {round}: no supplied ETag was accepted");
    }
}

// ---- M3 ----

#[cfg(unix)]
#[tokio::test]
async fn the_sweep_never_deletes_through_a_symlinked_directory() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    s.ensure_bucket(b, &setup()).await.unwrap();
    let bdir = fx.store.root().join(b);
    let outside = tempfile::tempdir().unwrap();
    let mut guarded = Vec::new();
    for sub in ["tmp", "uploads", "objects"] {
        let ext = outside.path().join(sub);
        std::fs::create_dir_all(&ext).unwrap();
        let victim = match sub {
            "tmp" => ext.join("stale"),
            "uploads" => ext.join("old-upload"),
            _ => {
                std::fs::create_dir_all(ext.join("ab")).unwrap();
                ext.join("ab").join("x.dead.bin")
            }
        };
        if sub == "uploads" {
            std::fs::create_dir_all(&victim).unwrap();
            std::fs::write(victim.join("key"), b"k").unwrap();
        } else {
            std::fs::write(&victim, b"x").unwrap();
        }
        backdate(&victim, 30);
        std::fs::remove_dir_all(bdir.join(sub)).unwrap();
        std::os::unix::fs::symlink(&ext, bdir.join(sub)).unwrap();
        guarded.push(victim);
    }
    let report = fx.store.sweep(SystemClock.now()).await.unwrap();
    assert_eq!(report, Default::default());
    for v in guarded {
        assert!(v.exists(), "{v:?} was deleted through a symlink");
    }
}

// ---- M4 ----

fn orphan_with_record(fx: &LocalStoreFixture, key: &str) -> (PathBuf, PathBuf) {
    let dir = object_dir(fx, key);
    let record = dir.join(format!("{}.json", hash(key)));
    let bin = names(&dir)
        .into_iter()
        .find(|n| n.ends_with(".bin"))
        .map(|n| dir.join(n))
        .unwrap();
    backdate(&bin, 2);
    (record, bin)
}

#[tokio::test]
async fn the_sweep_keeps_bytes_whose_record_is_malformed() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    s.put_object(b, "k", "text/plain", b"v".to_vec())
        .await
        .unwrap();
    let (record, bin) = orphan_with_record(&fx, "k");
    std::fs::write(&record, b"{not json").unwrap();
    fx.store.sweep(SystemClock.now()).await.unwrap();
    assert!(bin.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn the_sweep_keeps_bytes_whose_record_is_unreadable() {
    use std::os::unix::fs::PermissionsExt as _;
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    s.put_object(b, "k", "text/plain", b"v".to_vec())
        .await
        .unwrap();
    let (record, bin) = orphan_with_record(&fx, "k");
    std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&record).is_ok() {
        // Running as root: permissions do not apply.
        std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o644)).unwrap();
        return;
    }
    fx.store.sweep(SystemClock.now()).await.unwrap();
    std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(bin.exists());
}

#[tokio::test]
async fn the_sweep_still_removes_bytes_whose_record_is_missing() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    s.put_object(b, "k", "text/plain", b"v".to_vec())
        .await
        .unwrap();
    let (record, bin) = orphan_with_record(&fx, "k");
    std::fs::remove_file(&record).unwrap();
    let report = fx.store.sweep(SystemClock.now()).await.unwrap();
    assert_eq!(report.orphans_removed, 1);
    assert!(!bin.exists());
}
