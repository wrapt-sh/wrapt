//! `LocalDiskStore` behaviour the contract suite does not cover: layout, namespace, symlinks,
//! persisted ETags and reopening over damaged directories. Everything here is fictional.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt as _;
use sha2::{Digest, Sha256};
use wrapt_core::time::{Clock, SystemClock};
use wrapt_files::testing::LocalStoreFixture;
use wrapt_files::{BucketSetup, ObjectStore, StoreError};
use wrapt_files_api::CompletedPart;

const MIB: usize = 1024 * 1024;

fn hash(key: &str) -> String {
    Sha256::digest(key.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn object_dir(fx: &LocalStoreFixture, bucket: &str, key: &str) -> PathBuf {
    fx.store
        .root()
        .join(bucket)
        .join("objects")
        .join(&hash(key)[..2])
}

fn record_path(fx: &LocalStoreFixture, bucket: &str, key: &str) -> PathBuf {
    object_dir(fx, bucket, key).join(format!("{}.json", hash(key)))
}

fn bin_files(fx: &LocalStoreFixture, bucket: &str, key: &str) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(object_dir(fx, bucket, key)) else {
        return Vec::new();
    };
    rd.map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "bin"))
        .collect()
}

async fn put(store: &dyn ObjectStore, bucket: &str, key: &str, bytes: &[u8]) {
    store
        .put_object(bucket, key, "text/plain", bytes.to_vec())
        .await
        .unwrap();
}

async fn read(store: &dyn ObjectStore, bucket: &str, key: &str) -> Vec<u8> {
    let mut s = store.get_stream(bucket, key, None).await.unwrap();
    let mut out = Vec::new();
    while let Some(c) = s.body.next().await {
        out.extend_from_slice(&c.unwrap());
    }
    out
}

#[tokio::test]
async fn awkward_keys_coexist() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    let keys = ["a", "a/b", "a.json/b", "A", "a.json", "a/b.json"];
    for k in keys {
        put(s, b, k, k.as_bytes()).await;
    }
    for k in keys {
        assert_eq!(read(s, b, k).await, k.as_bytes(), "{k}");
    }
    let mut want: Vec<_> = keys.iter().map(|k| (*k).to_owned()).collect();
    want.sort();
    assert_eq!(s.list_keys(b, "").await.unwrap(), want);
    assert_eq!(s.delete_all_versions(b, "a").await.unwrap(), 1);
    assert_eq!(read(s, b, "a/b").await, b"a/b");
    assert_eq!(read(s, b, "A").await, b"A");
}

#[tokio::test]
async fn hostile_keys_prefixes_and_buckets_are_refused() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    for k in ["../x", "a/../b", "/abs", "a\\b", "", "a//b"] {
        assert!(
            matches!(
                s.put_object(b, k, "t/p", vec![]).await,
                Err(StoreError::Other(_))
            ),
            "{k}"
        );
        assert!(
            matches!(s.head(b, k).await, Err(StoreError::Other(_))),
            "{k}"
        );
    }
    assert!(s.list_keys(b, "../").await.is_err());
    assert!(s.put_object("../escape", "k", "t/p", vec![]).await.is_err());
    assert!(s.put_object("UPPER", "k", "t/p", vec![]).await.is_err());
    assert!(!fx.dir.path().join("escape").exists());
}

#[tokio::test]
async fn a_symlinked_record_is_refused() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    put(s, b, "victim", b"real").await;
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("planted.json");
    std::fs::copy(record_path(&fx, b, "victim"), &target).unwrap();
    let rec = record_path(&fx, b, "victim");
    std::fs::remove_file(&rec).unwrap();
    std::os::unix::fs::symlink(&target, &rec).unwrap();
    assert!(matches!(
        s.head(b, "victim").await,
        Err(StoreError::Other(_))
    ));
    assert!(matches!(
        s.get_stream(b, "victim", None).await,
        Err(StoreError::Other(_))
    ));
    assert!(matches!(
        s.put_object(b, "victim", "t/p", b"x".to_vec()).await,
        Err(StoreError::Other(_))
    ));
    assert!(
        !std::fs::read(&target).unwrap().is_empty(),
        "the target is untouched"
    );
}

#[tokio::test]
async fn a_symlinked_bucket_directory_is_refused() {
    let fx = LocalStoreFixture::new();
    let s = fx.store.as_ref();
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), fx.dir.path().join("evil")).unwrap();
    assert!(matches!(
        s.put_object("evil", "k", "t/p", b"x".to_vec()).await,
        Err(StoreError::Other(_))
    ));
    assert!(matches!(
        s.head("evil", "k").await,
        Err(StoreError::Other(_))
    ));
    assert!(matches!(
        s.list_keys("evil", "").await,
        Err(StoreError::Other(_))
    ));
    assert!(matches!(
        s.create_multipart("evil", "k").await,
        Err(StoreError::Other(_))
    ));
    assert_eq!(
        std::fs::read_dir(outside.path()).unwrap().count(),
        0,
        "nothing written outside"
    );
}

#[tokio::test]
async fn a_symlinked_bytes_file_is_refused() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    put(s, b, "k", b"real").await;
    let bin = bin_files(&fx, b, "k").pop().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("secret");
    std::fs::write(&target, b"secret").unwrap();
    std::fs::remove_file(&bin).unwrap();
    std::os::unix::fs::symlink(&target, &bin).unwrap();
    assert!(matches!(
        s.get_stream(b, "k", None).await,
        Err(StoreError::Other(_))
    ));
    assert!(matches!(s.head(b, "k").await, Err(StoreError::Other(_))));
}

#[tokio::test]
async fn a_multipart_etag_is_persisted_and_survives_the_upload_dir() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    let id = s.create_multipart(b, "m").await.unwrap();
    let e1 = s
        .upload_part(b, "m", &id, 1, Bytes::from_static(b"one"))
        .await
        .unwrap();
    let e2 = s
        .upload_part(b, "m", &id, 2, Bytes::from_static(b"two"))
        .await
        .unwrap();
    let uploads = fx.store.root().join(b).join("uploads").join(&id);
    assert!(uploads.exists());
    s.complete_multipart(
        b,
        "m",
        &id,
        &[
            CompletedPart { n: 1, etag: e1 },
            CompletedPart { n: 2, etag: e2 },
        ],
    )
    .await
    .unwrap();
    assert!(!uploads.exists(), "the upload dir is gone");
    let etag = s.head(b, "m").await.unwrap().unwrap().etag;
    let inner = etag.trim_matches('"');
    let (h, n) = inner.split_once('-').unwrap();
    assert_eq!((h.len(), n), (32, "2"), "{etag}");
    assert!(h.bytes().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(read(s, b, "m").await, b"onetwo");
    // after a restart too
    let again = fx.reopen();
    assert_eq!(again.head(b, "m").await.unwrap().unwrap().etag, etag);
}

#[tokio::test]
async fn complete_checks_the_etags_and_parts() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    let id = s.create_multipart(b, "m").await.unwrap();
    let e1 = s
        .upload_part(b, "m", &id, 1, Bytes::from_static(b"one"))
        .await
        .unwrap();
    let bad = CompletedPart {
        n: 1,
        etag: "\"00000000000000000000000000000000\"".into(),
    };
    assert!(matches!(
        s.complete_multipart(b, "m", &id, &[bad]).await,
        Err(StoreError::Other(_))
    ));
    let missing = CompletedPart {
        n: 2,
        etag: e1.clone(),
    };
    assert!(matches!(
        s.complete_multipart(b, "m", &id, &[missing]).await,
        Err(StoreError::Other(_))
    ));
    assert!(matches!(
        s.complete_multipart(b, "m", &id, &[]).await,
        Err(StoreError::Other(_))
    ));
    // the upload survives the refused attempts
    s.complete_multipart(b, "m", &id, &[CompletedPart { n: 1, etag: e1 }])
        .await
        .unwrap();
    // an upload id belongs to its key
    let id2 = s.create_multipart(b, "m2").await.unwrap();
    assert_eq!(
        s.list_parts(b, "other", &id2).await.unwrap_err(),
        StoreError::NoSuchUpload
    );
    assert_eq!(
        s.list_parts(b, "m2", "../..").await.unwrap_err(),
        StoreError::NoSuchUpload
    );
}

#[tokio::test]
async fn no_such_upload_after_abort_and_after_complete() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    let id = s.create_multipart(b, "k").await.unwrap();
    s.abort_multipart(b, "k", &id).await.unwrap();
    assert_eq!(
        s.list_parts(b, "k", &id).await.unwrap_err(),
        StoreError::NoSuchUpload
    );
    assert_eq!(
        s.upload_part(b, "k", &id, 1, Bytes::new()).await,
        Err(StoreError::NoSuchUpload)
    );
    let part = [CompletedPart {
        n: 1,
        etag: "\"x\"".into(),
    }];
    assert_eq!(
        s.complete_multipart(b, "k", &id, &part).await.unwrap_err(),
        StoreError::NoSuchUpload
    );

    let id = s.create_multipart(b, "k").await.unwrap();
    let e = s
        .upload_part(b, "k", &id, 1, Bytes::from_static(b"x"))
        .await
        .unwrap();
    let done = [CompletedPart { n: 1, etag: e }];
    s.complete_multipart(b, "k", &id, &done).await.unwrap();
    assert_eq!(
        s.complete_multipart(b, "k", &id, &done).await.unwrap_err(),
        StoreError::NoSuchUpload
    );
    assert_eq!(
        s.upload_part(b, "k", &id, 2, Bytes::new()).await,
        Err(StoreError::NoSuchUpload)
    );
}

#[tokio::test]
async fn reopening_over_orphan_bytes_a_missing_record_and_a_record_without_bytes() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    put(s, b, "keep", b"kept").await;
    put(s, b, "lost-record", b"data").await;
    put(s, b, "lost-bytes", b"data").await;

    // orphan bytes: a crash after the bytes were renamed, before the record
    let dir = object_dir(&fx, b, "never-committed");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{}.deadbeef.bin", hash("never-committed"))),
        b"orphan",
    )
    .unwrap();
    // a missing record
    std::fs::remove_file(record_path(&fx, b, "lost-record")).unwrap();
    // a record without bytes
    for bin in bin_files(&fx, b, "lost-bytes") {
        std::fs::remove_file(bin).unwrap();
    }

    let s = fx.reopen();
    assert_eq!(read(&s, b, "keep").await, b"kept");
    for k in ["never-committed", "lost-record", "lost-bytes"] {
        assert!(s.head(b, k).await.unwrap().is_none(), "{k}");
        assert_eq!(
            s.get_stream(b, k, None).await.unwrap_err(),
            StoreError::NotFound,
            "{k}"
        );
    }
    assert_eq!(s.list_keys(b, "").await.unwrap(), ["keep"]);
    for k in ["never-committed", "lost-record", "lost-bytes"] {
        put(&s, b, k, b"again").await;
        assert_eq!(read(&s, b, k).await, b"again");
    }
}

#[tokio::test]
async fn an_overwrite_leaves_one_bytes_file_and_the_new_content() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    put(s, b, "k", b"one").await;
    let first = s.head(b, "k").await.unwrap().unwrap().etag;
    put(s, b, "k", b"second").await;
    assert_ne!(s.head(b, "k").await.unwrap().unwrap().etag, first);
    assert_eq!(read(s, b, "k").await, b"second");
    assert_eq!(bin_files(&fx, b, "k").len(), 1);
    // no temp files are left behind
    let tmp = fx.store.root().join(b).join("tmp");
    assert_eq!(std::fs::read_dir(tmp).unwrap().count(), 0);
}

#[tokio::test]
async fn list_keys_with_empty_and_partial_prefixes() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    assert!(
        s.list_keys(b, "").await.unwrap().is_empty(),
        "an unknown bucket lists nothing"
    );
    for k in ["docs/a", "docs/b", "docs2/c", "img/d"] {
        put(s, b, k, b"x").await;
    }
    assert_eq!(s.list_keys(b, "").await.unwrap().len(), 4);
    assert_eq!(
        s.list_keys(b, "do").await.unwrap(),
        ["docs/a", "docs/b", "docs2/c"]
    );
    assert_eq!(s.list_keys(b, "docs/").await.unwrap(), ["docs/a", "docs/b"]);
    assert_eq!(s.list_keys(b, "docs/a").await.unwrap(), ["docs/a"]);
    assert!(s.list_keys(b, "z").await.unwrap().is_empty());
}

#[tokio::test]
async fn a_big_object_by_multipart_and_single_put_reads_back_by_hash() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    let data: Vec<u8> = (0..24 * MIB)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    let want: [u8; 32] = Sha256::digest(&data).into();
    let id = s.create_multipart(b, "big/m").await.unwrap();
    let mut parts = Vec::new();
    for (i, c) in data.chunks(8 * MIB).enumerate() {
        let n = u32::try_from(i + 1).unwrap();
        let etag = s
            .upload_part(b, "big/m", &id, n, Bytes::copy_from_slice(c))
            .await
            .unwrap();
        parts.push(CompletedPart { n, etag });
    }
    s.complete_multipart(b, "big/m", &id, &parts).await.unwrap();
    s.put_object(b, "big/s", "application/octet-stream", data)
        .await
        .unwrap();
    for k in ["big/m", "big/s"] {
        let mut hasher = Sha256::new();
        let mut st = s.get_stream(b, k, None).await.unwrap();
        assert_eq!(st.total, (24 * MIB) as u64);
        while let Some(c) = st.body.next().await {
            hasher.update(c.unwrap());
        }
        assert_eq!(<[u8; 32]>::from(hasher.finalize()), want, "{k}");
        assert_eq!(s.sha256(b, k).await.unwrap(), want);
    }
}

#[tokio::test]
async fn an_empty_object_and_ranges() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    put(s, b, "e", b"").await;
    assert_eq!(s.head(b, "e").await.unwrap().unwrap().size, 0);
    assert!(read(s, b, "e").await.is_empty());
    assert!(s.read_range(b, "e", 5..10).await.unwrap().is_empty());
    put(s, b, "r", b"0123456789").await;
    assert_eq!(s.read_range(b, "r", 8..100).await.unwrap(), b"89");
    assert!(s.read_range(b, "r", 20..30).await.unwrap().is_empty());
}

#[tokio::test]
async fn buckets_are_set_up_idempotently_and_recorded() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    let setup = BucketSetup {
        cors_origin: "http://app.example".into(),
        abort_incomplete_after_days: 7,
        staging_expire_after_days: 1,
    };
    s.ensure_bucket(b, &setup).await.unwrap();
    s.ensure_bucket(b, &setup).await.unwrap();
    let meta = fx.store.bucket_meta(b).await.unwrap().unwrap();
    assert_eq!(meta.abort_incomplete_after_days, Some(7));
    assert_eq!(meta.staging_expire_after_days, Some(1));
    s.ensure_expiring_bucket("logs", 30).await.unwrap();
    s.ensure_expiring_bucket("logs", 30).await.unwrap();
    assert_eq!(
        fx.store
            .bucket_meta("logs")
            .await
            .unwrap()
            .unwrap()
            .expire_after_days,
        Some(30)
    );
    assert!(s.ensure_expiring_bucket("logs", 0).await.is_err());
    // writes create a bucket nobody set up
    put(s, "lazy-bucket", "k", b"x").await;
    assert_eq!(read(s, "lazy-bucket", "k").await, b"x");
}

#[tokio::test]
async fn presigned_urls_name_the_blob_origin_and_verify() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    let now = SystemClock.now();
    assert_eq!(s.presign_ttl_cap(now).await.unwrap(), None);
    let url = s
        .presign_get(
            b,
            "dir/a b+c.txt",
            Duration::from_secs(300),
            now,
            "image/svg+xml",
            "inline; filename=\"é.svg\"",
        )
        .await
        .unwrap();
    assert!(
        url.starts_with(&format!(
            "http://127.0.0.1:8090/b/{b}/dir/a%20b%2Bc.txt?op=get&exp="
        )),
        "{url}"
    );
    let v = fx.store.verify_url_now(&url).unwrap();
    assert_eq!(
        (v.key.as_str(), v.ct.as_deref()),
        ("dir/a b+c.txt", Some("image/svg+xml"))
    );
    assert_eq!(v.cd.as_deref(), Some("inline; filename=\"é.svg\""));
    let future = now.as_jiff().as_second() + 301;
    assert!(fx.store.verify_url(&url, future).is_err(), "expired");
    let tampered = url.replace("op=get", "op=put");
    assert!(fx.store.verify_url_now(&tampered).is_err());
    let part = s
        .presign_part(b, "k", "abc", 3, Duration::from_secs(60), now)
        .await
        .unwrap();
    assert_eq!(fx.store.verify_url_now(&part).unwrap().part, Some(3));
    // another directory has its own key unless one is configured
    let other = LocalStoreFixture::new();
    assert!(other.store.verify_url_now(&url).is_err());
    // a second store over the same directory shares the persisted key
    assert!(fx.reopen().verify_url_now(&url).is_ok());
}

#[tokio::test]
async fn copy_keeps_content_type_and_cache_control() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    s.put_object_with_cache_control(b, "src", "application/json", "no-cache", b"{}".to_vec())
        .await
        .unwrap();
    let etag = s.head(b, "src").await.unwrap().unwrap().etag;
    s.copy(b, "src", "dst", &etag).await.unwrap();
    let opened = fx.store.open_for_get(b, "dst", None).await.unwrap();
    assert_eq!(opened.record.content_type, "application/json");
    assert_eq!(opened.record.cache_control.as_deref(), Some("no-cache"));
    assert_eq!(s.head(b, "dst").await.unwrap().unwrap().etag, etag);
}

// ---- the lifecycle sweep (plan T6) ----

fn backdate(path: &std::path::Path, days: u64) {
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

#[tokio::test]
async fn sweep_expires_incoming_objects_only_past_their_age() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    s.ensure_bucket(b, &setup()).await.unwrap();
    for k in ["incoming/old.bin", "incoming/fresh.bin", "keep/old.bin"] {
        put(s, b, k, k.as_bytes()).await;
    }
    for k in ["incoming/old.bin", "keep/old.bin"] {
        backdate(&record_path(&fx, b, k), 3);
    }
    let now = SystemClock.now();
    let report = fx.store.sweep(now).await.unwrap();
    assert_eq!(report.objects_expired, 1);
    assert_eq!(
        s.list_keys(b, "").await.unwrap(),
        vec!["incoming/fresh.bin", "keep/old.bin"]
    );
    assert!(bin_files(&fx, b, "incoming/old.bin").is_empty());
    // The fixed clock decides: a day and a half later the fresh one has expired too, and the
    // object outside `incoming/` never does in a non-expiring bucket.
    let later = wrapt_core::Timestamp::from_jiff(
        now.as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(36 * 3600))
            .unwrap(),
    );
    assert_eq!(fx.store.sweep(later).await.unwrap().objects_expired, 1);
    assert_eq!(s.list_keys(b, "").await.unwrap(), vec!["keep/old.bin"]);
    assert_eq!(fx.store.sweep(later).await.unwrap(), Default::default());
}

#[tokio::test]
async fn sweep_aborts_old_uploads_and_removes_stale_files() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    s.ensure_bucket(b, &setup()).await.unwrap();
    put(s, b, "live.txt", b"live").await;
    let old = s.create_multipart(b, "m/old").await.unwrap();
    let fresh = s.create_multipart(b, "m/fresh").await.unwrap();
    let bdir = fx.store.root().join(b);
    backdate(&bdir.join("uploads").join(&old), 8);
    backdate(&bdir.join("uploads").join(&fresh), 6);

    let stale_tmp = bdir.join("tmp").join("stale");
    let fresh_tmp = bdir.join("tmp").join("fresh");
    std::fs::write(&stale_tmp, b"x").unwrap();
    std::fs::write(&fresh_tmp, b"x").unwrap();
    backdate(&stale_tmp, 2);

    let dir = object_dir(&fx, b, "live.txt");
    let h = hash("live.txt");
    let stale_orphan = dir.join(format!("{h}.deadbeef.bin"));
    let fresh_orphan = dir.join(format!("{h}.cafe.bin"));
    std::fs::write(&stale_orphan, b"x").unwrap();
    std::fs::write(&fresh_orphan, b"x").unwrap();
    backdate(&stale_orphan, 2);
    // An orphan directory of a record that is gone.
    let lone = object_dir(&fx, b, "gone");
    std::fs::create_dir_all(&lone).unwrap();
    let lone_bin = lone.join(format!("{}.abc.bin", hash("gone")));
    std::fs::write(&lone_bin, b"x").unwrap();
    backdate(&lone_bin, 3);

    let report = fx.store.sweep(SystemClock.now()).await.unwrap();
    assert_eq!(report.uploads_aborted, 1);
    assert_eq!(report.tmp_removed, 1);
    assert_eq!(report.orphans_removed, 2);
    assert!(!bdir.join("uploads").join(&old).exists());
    assert!(bdir.join("uploads").join(&fresh).exists());
    assert!(!stale_tmp.exists() && fresh_tmp.exists());
    assert!(!stale_orphan.exists() && fresh_orphan.exists() && !lone_bin.exists());
    // The live object and its bytes are untouched.
    assert_eq!(read(s, b, "live.txt").await, b"live");
    assert!(
        s.list_parts(b, "m/fresh", &fresh).await.is_ok(),
        "the young upload is still there"
    );
}

#[tokio::test]
async fn sweep_expires_every_object_of_an_expiring_bucket() {
    let fx = LocalStoreFixture::new();
    let (s, b) = (fx.store.as_ref(), fx.bucket.as_str());
    s.ensure_expiring_bucket(b, 2).await.unwrap();
    put(s, b, "old/a", b"a").await;
    put(s, b, "new/b", b"b").await;
    backdate(&record_path(&fx, b, "old/a"), 3);
    let report = fx.store.sweep(SystemClock.now()).await.unwrap();
    assert_eq!(report.objects_expired, 1);
    assert_eq!(s.list_keys(b, "").await.unwrap(), vec!["new/b"]);
    assert!(bin_files(&fx, b, "old/a").is_empty());
}

#[tokio::test]
async fn the_sweeper_runs_once_at_start_and_ends_with_the_store() {
    let fx = LocalStoreFixture::new();
    let b = fx.bucket.clone();
    fx.store.ensure_bucket(&b, &setup()).await.unwrap();
    put(fx.store.as_ref(), &b, "incoming/x", b"x").await;
    backdate(&record_path(&fx, &b, "incoming/x"), 3);
    wrapt_files::spawn_sweeper(&fx.store, std::sync::Arc::new(SystemClock));
    for _ in 0..100 {
        if fx.store.list_keys(&b, "").await.unwrap().is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the first sweep did not run");
}
