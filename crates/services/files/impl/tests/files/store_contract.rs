//! The `ObjectStore` contract, run against Garage (`S3Store`; skipped without
//! `WRAPT_TEST_S3_*`, a failure under `CI`) and `LocalDiskStore`. Everything is fictional.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt as _;
use sha2::{Digest, Sha256};
use wrapt_core::Timestamp;
use wrapt_core::time::{Clock, SystemClock};
use wrapt_files::testing::{GarageStore, LOCAL_BLOB_ORIGIN, LocalStoreFixture};
use wrapt_files::{LocalDiskStore, ObjectStore, StoreError};
use wrapt_files_api::CompletedPart;

const MIB: usize = 1024 * 1024;

fn now() -> Timestamp {
    SystemClock.now()
}

/// What a fetch of a presigned GET URL answered.
struct Fetched {
    status: u16,
    content_type: Option<String>,
    content_disposition: Option<String>,
    cache_control: Option<String>,
    body: Vec<u8>,
}

/// How a test reaches a presigned URL.
#[async_trait]
trait BlobClient: Send + Sync {
    async fn fetch(&self, url: &str) -> Fetched;
    /// PUTs `bytes`; the answer's `ETag` when it has one.
    async fn upload(&self, url: &str, bytes: Vec<u8>) -> Option<String>;
}

struct HttpClient(reqwest::Client);

#[async_trait]
impl BlobClient for HttpClient {
    async fn fetch(&self, url: &str) -> Fetched {
        let res = self.0.get(url).send().await.unwrap();
        let header = |n: &str| {
            res.headers()
                .get(n)
                .and_then(|v| v.to_str().ok())
                .map(ToOwned::to_owned)
        };
        let (status, content_type, content_disposition, cache_control) = (
            res.status().as_u16(),
            header("content-type"),
            header("content-disposition"),
            header("cache-control"),
        );
        Fetched {
            status,
            content_type,
            content_disposition,
            cache_control,
            body: res.bytes().await.unwrap().to_vec(),
        }
    }

    async fn upload(&self, url: &str, bytes: Vec<u8>) -> Option<String> {
        let res = self.0.put(url).body(bytes).send().await.unwrap();
        assert!(res.status().is_success(), "PUT failed: {}", res.status());
        res.headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned)
    }
}

/// The local store reached over real HTTP: its URLs name the configured blob origin, which the
/// test rebases onto the ephemeral listener serving `blob_router`.
struct LocalHttpClient {
    inner: HttpClient,
    base: String,
}

impl LocalHttpClient {
    fn rebase(&self, url: &str) -> String {
        let path = url.strip_prefix(LOCAL_BLOB_ORIGIN).expect("a blob URL");
        format!("{}{path}", self.base)
    }
}

#[async_trait]
impl BlobClient for LocalHttpClient {
    async fn fetch(&self, url: &str) -> Fetched {
        self.inner.fetch(&self.rebase(url)).await
    }

    async fn upload(&self, url: &str, bytes: Vec<u8>) -> Option<String> {
        self.inner.upload(&self.rebase(url), bytes).await
    }
}

async fn serve_local(store: Arc<LocalDiskStore>) -> String {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let router = wrapt_files::blob_router(store, Arc::new(SystemClock), None);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

struct Fixture {
    store: Arc<dyn ObjectStore>,
    bucket: String,
    name: &'static str,
    blob: Box<dyn BlobClient>,
    _keep: Option<LocalStoreFixture>,
}

async fn fixtures() -> Vec<Fixture> {
    let mut out = Vec::new();
    let local = LocalStoreFixture::new();
    let base = serve_local(local.store.clone()).await;
    out.push(Fixture {
        store: local.store.clone(),
        bucket: local.bucket.clone(),
        name: "local",
        blob: Box::new(LocalHttpClient {
            inner: HttpClient(reqwest::Client::builder().no_proxy().build().unwrap()),
            base,
        }),
        _keep: Some(local),
    });
    if let Some(g) = GarageStore::connect().await {
        let _ = rustls::crypto::ring::default_provider().install_default();
        out.push(Fixture {
            bucket: g.bucket("files").await,
            store: g.store.clone(),
            name: "garage",
            blob: Box::new(HttpClient(reqwest::Client::new())),
            _keep: None,
        });
    }
    out
}

macro_rules! contract {
    ($($name:ident),* $(,)?) => {
        mod run {
            use super::*;
            $(
                #[tokio::test]
                async fn $name() {
                    for fx in fixtures().await {
                        eprintln!("contract {} on {}", stringify!($name), fx.name);
                        super::$name(&fx).await;
                    }
                }
            )*
        }
    };
}

contract!(
    presigned_put_then_get_carries_the_requested_headers,
    empty_object,
    ranged_reads_clamp_and_sha256_matches,
    head_of_a_missing_key_is_none,
    copy_with_matching_and_stale_etag,
    multipart_with_presigned_parts_lists_completes_and_aborts,
    direct_upload_part_completes,
    delete_is_idempotent,
    list_keys_by_prefix,
    list_objects_reports_sizes_by_prefix,
    big_objects_by_multipart_and_single_put,
    cache_control_is_stored,
    head_reports_the_content_type_of_single_and_multipart_writes,
);

async fn read_all(fx: &Fixture, key: &str) -> Vec<u8> {
    let mut s = fx.store.get_stream(&fx.bucket, key, None).await.unwrap();
    let mut out = Vec::new();
    while let Some(c) = s.body.next().await {
        out.extend_from_slice(&c.unwrap());
    }
    out
}

async fn put_via_url(fx: &Fixture, key: &str, bytes: Vec<u8>) {
    let url = fx
        .store
        .presign_put(&fx.bucket, key, Duration::from_secs(3600), now())
        .await
        .unwrap();
    fx.blob.upload(&url, bytes).await;
}

async fn presigned_put_then_get_carries_the_requested_headers(fx: &Fixture) {
    put_via_url(fx, "incoming/a", b"hello files".to_vec()).await;
    let head = fx
        .store
        .head(&fx.bucket, "incoming/a")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(head.size, 11);
    assert!(head.etag.starts_with('"'), "{}", head.etag);
    let url = fx
        .store
        .presign_get(
            &fx.bucket,
            "incoming/a",
            Duration::from_secs(300),
            now(),
            "text/plain",
            "attachment; filename=\"a b.txt\"",
        )
        .await
        .unwrap();
    let res = fx.blob.fetch(&url).await;
    assert_eq!(res.status, 200);
    assert_eq!(res.content_type.as_deref(), Some("text/plain"));
    assert_eq!(
        res.content_disposition.as_deref(),
        Some("attachment; filename=\"a b.txt\"")
    );
    assert_eq!(res.body, b"hello files");
}

async fn empty_object(fx: &Fixture) {
    put_via_url(fx, "empty", Vec::new()).await;
    assert_eq!(
        fx.store
            .head(&fx.bucket, "empty")
            .await
            .unwrap()
            .unwrap()
            .size,
        0
    );
    assert!(
        fx.store
            .read_range(&fx.bucket, "empty", 0..8192)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(read_all(fx, "empty").await.is_empty());
    let digest: [u8; 32] = Sha256::digest(b"").into();
    assert_eq!(fx.store.sha256(&fx.bucket, "empty").await.unwrap(), digest);
}

async fn ranged_reads_clamp_and_sha256_matches(fx: &Fixture) {
    put_via_url(fx, "r", b"hello files".to_vec()).await;
    let read = |r: std::ops::Range<u64>| fx.store.read_range(&fx.bucket, "r", r);
    assert_eq!(read(0..5).await.unwrap(), b"hello");
    assert_eq!(read(6..1000).await.unwrap(), b"files");
    assert_eq!(read(3..3).await.unwrap(), b"");
    let mut s = fx
        .store
        .get_stream(&fx.bucket, "r", Some(2..7))
        .await
        .unwrap();
    assert_eq!(s.total, 11);
    let mut got = Vec::new();
    while let Some(c) = s.body.next().await {
        got.extend_from_slice(&c.unwrap());
    }
    assert_eq!(got, b"llo f");
    let digest: [u8; 32] = Sha256::digest(b"hello files").into();
    assert_eq!(fx.store.sha256(&fx.bucket, "r").await.unwrap(), digest);
    assert_eq!(
        fx.store
            .get_stream(&fx.bucket, "missing", None)
            .await
            .unwrap_err(),
        StoreError::NotFound
    );
}

async fn head_of_a_missing_key_is_none(fx: &Fixture) {
    assert!(
        fx.store
            .head(&fx.bucket, "missing")
            .await
            .unwrap()
            .is_none()
    );
}

async fn copy_with_matching_and_stale_etag(fx: &Fixture) {
    put_via_url(fx, "incoming/x", b"first".to_vec()).await;
    let etag = fx
        .store
        .head(&fx.bucket, "incoming/x")
        .await
        .unwrap()
        .unwrap()
        .etag;
    fx.store
        .copy(&fx.bucket, "incoming/x", "final/x", &etag)
        .await
        .unwrap();
    assert_eq!(
        fx.store
            .read_range(&fx.bucket, "final/x", 0..100)
            .await
            .unwrap(),
        b"first"
    );
    put_via_url(fx, "incoming/x", b"second!".to_vec()).await;
    assert_eq!(
        fx.store
            .copy(&fx.bucket, "incoming/x", "final/y", &etag)
            .await
            .unwrap_err(),
        StoreError::PreconditionFailed
    );
    assert!(
        fx.store
            .head(&fx.bucket, "final/y")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        fx.store
            .copy(&fx.bucket, "incoming/none", "final/z", &etag)
            .await
            .unwrap_err(),
        StoreError::NotFound
    );
}

async fn multipart_with_presigned_parts_lists_completes_and_aborts(fx: &Fixture) {
    let (store, bucket) = (&fx.store, &fx.bucket);
    let key = "owner/file/multipart";
    let id = store.create_multipart(bucket, key).await.unwrap();
    assert!(store.list_parts(bucket, key, &id).await.unwrap().is_empty());
    let first = vec![1u8; 5 * MIB];
    let second = vec![2u8; 1234];
    // upload out of order: the listing and the result are in part order
    for (n, body) in [(2, second.clone()), (1, first.clone())] {
        let url = store
            .presign_part(bucket, key, &id, n, Duration::from_secs(3600), now())
            .await
            .unwrap();
        fx.blob.upload(&url, body).await;
    }
    let parts = store.list_parts(bucket, key, &id).await.unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!((parts[0].n, parts[0].size), (1, (5 * MIB) as u64));
    assert_eq!((parts[1].n, parts[1].size), (2, 1234));
    let completed: Vec<CompletedPart> = parts
        .iter()
        .map(|p| CompletedPart {
            n: p.n,
            etag: p.etag.clone(),
        })
        .collect();
    store
        .complete_multipart(bucket, key, &id, &completed)
        .await
        .unwrap();
    let head = store.head(bucket, key).await.unwrap().unwrap();
    assert_eq!(head.size, (5 * MIB + 1234) as u64);
    let mut all = first;
    all.extend(second);
    let digest: [u8; 32] = Sha256::digest(&all).into();
    assert_eq!(store.sha256(bucket, key).await.unwrap(), digest);
    assert_eq!(
        store.list_parts(bucket, key, &id).await.unwrap_err(),
        StoreError::NoSuchUpload
    );
    assert_eq!(
        store
            .complete_multipart(bucket, key, &id, &completed)
            .await
            .unwrap_err(),
        StoreError::NoSuchUpload
    );

    // abort, twice, and an id never known
    let id = store.create_multipart(bucket, key).await.unwrap();
    let url = store
        .presign_part(bucket, key, &id, 1, Duration::from_secs(3600), now())
        .await
        .unwrap();
    fx.blob.upload(&url, vec![7u8; 5 * MIB]).await;
    store.abort_multipart(bucket, key, &id).await.unwrap();
    assert_eq!(
        store.list_parts(bucket, key, &id).await.unwrap_err(),
        StoreError::NoSuchUpload
    );
    store.abort_multipart(bucket, key, &id).await.unwrap();
    store
        .abort_multipart(bucket, key, "never-existed")
        .await
        .unwrap();
}

async fn direct_upload_part_completes(fx: &Fixture) {
    let (store, bucket) = (&fx.store, &fx.bucket);
    let key = "owner/raw/v1/attempt/source.mp4";
    let id = store.create_multipart(bucket, key).await.unwrap();
    let e1 = store
        .upload_part(bucket, key, &id, 1, vec![1u8; 5 * MIB].into())
        .await
        .unwrap();
    let e2 = store
        .upload_part(bucket, key, &id, 2, vec![2u8; 1000].into())
        .await
        .unwrap();
    assert!(e1.starts_with('"') && e2.starts_with('"'), "{e1} {e2}");
    store
        .complete_multipart(
            bucket,
            key,
            &id,
            &[
                CompletedPart { n: 1, etag: e1 },
                CompletedPart { n: 2, etag: e2 },
            ],
        )
        .await
        .unwrap();
    assert_eq!(
        store.head(bucket, key).await.unwrap().unwrap().size,
        (5 * MIB + 1000) as u64
    );
    assert_eq!(
        store
            .upload_part(bucket, key, &id, 3, vec![0u8; 10].into())
            .await,
        Err(StoreError::NoSuchUpload)
    );
}

async fn delete_is_idempotent(fx: &Fixture) {
    put_via_url(fx, "gone/1", b"bytes".to_vec()).await;
    assert_eq!(
        fx.store
            .delete_all_versions(&fx.bucket, "gone/1")
            .await
            .unwrap(),
        1
    );
    assert!(fx.store.head(&fx.bucket, "gone/1").await.unwrap().is_none());
    assert_eq!(
        fx.store
            .delete_all_versions(&fx.bucket, "gone/1")
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        fx.store
            .delete_all_versions(&fx.bucket, "never/was")
            .await
            .unwrap(),
        0
    );
}

async fn list_keys_by_prefix(fx: &Fixture) {
    let keys = [
        "tasks/task/o1/a/f1/1",
        "tasks/task/o1/a/f2/1",
        "tasks/task/o1/b/f3/m",
        "tasks/task/o10/a/f4/1",
        "incoming/f1",
        "a",
        "a/b",
    ];
    for key in keys {
        put_via_url(fx, key, b"x".to_vec()).await;
    }
    let list = |p: &'static str| fx.store.list_keys(&fx.bucket, p);
    assert_eq!(
        list("tasks/task/o1/").await.unwrap(),
        [
            "tasks/task/o1/a/f1/1",
            "tasks/task/o1/a/f2/1",
            "tasks/task/o1/b/f3/m"
        ]
    );
    assert!(list("nothing/").await.unwrap().is_empty());
    let mut all: Vec<String> = keys.iter().map(|k| (*k).to_owned()).collect();
    all.sort();
    assert_eq!(list("").await.unwrap(), all);
    // the pair `a` and `a/b`: the partial prefix matches both, the slash prefix only the child
    assert_eq!(list("a").await.unwrap(), ["a", "a/b"]);
    assert_eq!(list("a/").await.unwrap(), ["a/b"]);
    assert_eq!(list("tasks/task/o1").await.unwrap().len(), 4);
}

/// The move's inventory (OV4f D4): every object under a prefix with its size, sorted by key.
async fn list_objects_reports_sizes_by_prefix(fx: &Fixture) {
    put_via_url(fx, "inv/b", b"12345".to_vec()).await;
    put_via_url(fx, "inv/a", b"1".to_vec()).await;
    put_via_url(fx, "inv/sub/c", Vec::new()).await;
    put_via_url(fx, "other", b"xx".to_vec()).await;
    let listed = fx.store.list_objects(&fx.bucket, "inv/").await.unwrap();
    let pairs: Vec<(&str, u64)> = listed.iter().map(|o| (o.key.as_str(), o.size)).collect();
    assert_eq!(pairs, [("inv/a", 1), ("inv/b", 5), ("inv/sub/c", 0)]);
    assert!(
        fx.store
            .list_objects(&fx.bucket, "nothing/")
            .await
            .unwrap()
            .is_empty()
    );
    let everything = fx.store.list_objects(&fx.bucket, "").await.unwrap();
    assert!(everything.iter().any(|o| o.key == "other" && o.size == 2));
}

async fn big_objects_by_multipart_and_single_put(fx: &Fixture) {
    let size = 24 * MIB;
    let data: Vec<u8> = (0..size)
        .map(|i| u8::try_from((i.wrapping_mul(31) >> 3) & 0xff).unwrap())
        .collect();
    let digest: [u8; 32] = Sha256::digest(&data).into();

    let key = "big/multipart";
    let id = fx.store.create_multipart(&fx.bucket, key).await.unwrap();
    let mut completed = Vec::new();
    for (i, chunk) in data.chunks(8 * MIB).enumerate() {
        let n = u32::try_from(i + 1).unwrap();
        let url = fx
            .store
            .presign_part(&fx.bucket, key, &id, n, Duration::from_secs(3600), now())
            .await
            .unwrap();
        let etag = fx
            .blob
            .upload(&url, chunk.to_vec())
            .await
            .expect("part ETag");
        completed.push(CompletedPart { n, etag });
    }
    fx.store
        .complete_multipart(&fx.bucket, key, &id, &completed)
        .await
        .unwrap();
    assert_eq!(
        fx.store.head(&fx.bucket, key).await.unwrap().unwrap().size,
        size as u64
    );
    assert_eq!(hash_stream(fx, key).await, digest);

    put_via_url(fx, "big/single", data).await;
    assert_eq!(hash_stream(fx, "big/single").await, digest);
}

async fn hash_stream(fx: &Fixture, key: &str) -> [u8; 32] {
    let mut s = fx.store.get_stream(&fx.bucket, key, None).await.unwrap();
    let mut h = Sha256::new();
    let mut max_chunk = 0;
    while let Some(c) = s.body.next().await {
        let c = c.unwrap();
        max_chunk = max_chunk.max(c.len());
        h.update(&c);
    }
    assert!(
        max_chunk <= 16 * MIB,
        "the stream is chunked, not one buffer"
    );
    h.finalize().into()
}

async fn cache_control_is_stored(fx: &Fixture) {
    let cc = "public, max-age=30, stale-while-revalidate=300";
    fx.store
        .put_object_with_cache_control(
            &fx.bucket,
            "flags/v1/sdk.json",
            "application/json",
            cc,
            b"{}".to_vec(),
        )
        .await
        .unwrap();
    let url = fx
        .store
        .presign_get(
            &fx.bucket,
            "flags/v1/sdk.json",
            Duration::from_secs(300),
            now(),
            "application/json",
            "inline",
        )
        .await
        .unwrap();
    let res = fx.blob.fetch(&url).await;
    assert_eq!(res.status, 200);
    assert_eq!(res.cache_control.as_deref(), Some(cc));
    assert_eq!(res.body, b"{}");
}

/// The move's export reads the content type of every object back and its restore writes it again
/// (OV4f plan D2): a single put and a typed multipart upload keep the type they were given.
async fn head_reports_the_content_type_of_single_and_multipart_writes(fx: &Fixture) {
    let (store, bucket) = (&fx.store, &fx.bucket);
    store
        .put_object(
            bucket,
            "types/picture.png",
            "image/png",
            b"png bytes".to_vec(),
        )
        .await
        .unwrap();
    let head = store
        .head(bucket, "types/picture.png")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(head.content_type.as_deref(), Some("image/png"));

    let key = "types/book.pdf";
    let id = store
        .create_multipart_typed(bucket, key, "application/pdf")
        .await
        .unwrap();
    let e1 = store
        .upload_part(bucket, key, &id, 1, vec![1u8; 5 * MIB].into())
        .await
        .unwrap();
    let e2 = store
        .upload_part(bucket, key, &id, 2, vec![2u8; 1000].into())
        .await
        .unwrap();
    store
        .complete_multipart(
            bucket,
            key,
            &id,
            &[
                CompletedPart { n: 1, etag: e1 },
                CompletedPart { n: 2, etag: e2 },
            ],
        )
        .await
        .unwrap();
    let head = store.head(bucket, key).await.unwrap().unwrap();
    assert_eq!(head.content_type.as_deref(), Some("application/pdf"));
    assert_eq!(head.size, (5 * MIB + 1000) as u64);
}
