//! The store seam (plan D4): the only code that touches S3.
//!
//! [`ObjectStore`] is what the service uses; [`S3Store`] implements it with `aws-sdk-s3`
//! (Garage locally), [`MemoryStore`](memory::MemoryStore) (feature `testing`) in memory.
//! Nothing here logs or returns a key, URL or credential in an error message that a client sees.

use std::fmt;
use std::ops::Range;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use wrapt_core::Timestamp;
use wrapt_files_api::CompletedPart;

mod credentials;
pub mod local;
pub mod s3;

#[cfg(feature = "testing")]
pub mod memory;

pub use local::LocalDiskStore;
pub use s3::S3Store;

/// What a store call can fail with.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    /// The bucket or key does not exist.
    #[error("object not found")]
    NotFound,
    /// A precondition (`If-Match` of a copy) did not hold.
    #[error("precondition failed")]
    PreconditionFailed,
    /// The multipart upload id is unknown (never created, aborted or completed).
    #[error("no such multipart upload")]
    NoSuchUpload,
    /// The store cannot be reached, timed out or answered 5xx.
    #[error("the store is unavailable: {0}")]
    Unavailable(String),
    /// Any other failure (a refused request, an unexpected answer).
    #[error("store error: {0}")]
    Other(String),
}

/// Result of a store call.
pub type StoreResult<T> = Result<T, StoreError>;

/// A stream of an object's bytes.
pub type ByteStream = futures_core::stream::BoxStream<'static, StoreResult<Bytes>>;

/// An object (or a range of it) being read.
pub struct ObjectStream {
    /// The size of the whole object, whatever range is being read.
    pub total: u64,
    /// The bytes.
    pub body: ByteStream,
}

impl fmt::Debug for ObjectStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ObjectStream")
            .field("total", &self.total)
            .finish_non_exhaustive()
    }
}

/// Size and ETag of a stored object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectHead {
    /// Size in bytes.
    pub size: u64,
    /// The store's ETag, quotes included.
    pub etag: String,
    /// The content type the object was written with, when the store keeps one (the move's
    /// export carries it to the new server, OV4f plan D2).
    pub content_type: Option<String>,
}

/// One object as a listing shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectEntry {
    /// The key.
    pub key: String,
    /// Size in bytes.
    pub size: u64,
}

/// A part of a multipart upload, as the store lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredPart {
    /// The part number, from 1.
    pub n: u32,
    /// The ETag, quotes included.
    pub etag: String,
    /// Size in bytes.
    pub size: u64,
}

/// What [`ObjectStore::ensure_bucket`] sets up on a bucket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BucketSetup {
    /// The app origin browsers PUT from (CORS `AllowedOrigins`), e.g. `http://127.0.0.1:5173`.
    pub cors_origin: String,
    /// Abort incomplete multipart uploads after this many days (ADR-0014: 7).
    pub abort_incomplete_after_days: u32,
    /// Expire objects under `incoming/` this many days after they are written (1).
    pub staging_expire_after_days: u32,
}

/// The object store. Keys and buckets are plain strings; presigned URLs point at the store's
/// public origin; `start` is the clock reading the signature starts at (tests pass a fixed one).
#[async_trait]
pub trait ObjectStore: Send + Sync + fmt::Debug {
    /// Whether this store can be used at all. `false` only for [`UnavailableStore`]: the
    /// service answers `Unavailable` for every call without touching the database.
    fn is_available(&self) -> bool {
        true
    }

    /// Writes bytes directly, with the supplied content type (no presigned client upload).
    async fn put_object(
        &self,
        bucket: &str,
        key: &str,
        content_type: &str,
        bytes: Vec<u8>,
    ) -> StoreResult<()>;

    /// [`put_object`](Self::put_object) with a `Cache-Control` header stored as object metadata,
    /// for objects that browsers or a CDN fetch without credentials (the flags payloads of
    /// ADR-0071).
    async fn put_object_with_cache_control(
        &self,
        bucket: &str,
        key: &str,
        content_type: &str,
        cache_control: &str,
        bytes: Vec<u8>,
    ) -> StoreResult<()>;

    /// The longest lifetime a URL presigned at `start` can have: the time left on the
    /// temporary credentials that sign it. `None` when the credentials do not expire. Presigns
    /// cap their `ttl` at it themselves; callers that report an expiry read it first.
    async fn presign_ttl_cap(&self, start: Timestamp) -> StoreResult<Option<Duration>> {
        let _ = start;
        Ok(None)
    }

    /// A presigned PUT of `bucket/key`.
    async fn presign_put(
        &self,
        bucket: &str,
        key: &str,
        ttl: Duration,
        start: Timestamp,
    ) -> StoreResult<String>;

    /// [`presign_put`](Self::presign_put) for a program that runs beside this server: at the
    /// address the server itself uses, which need not be the one browsers use. The default is a
    /// store with one address.
    async fn presign_put_beside(
        &self,
        bucket: &str,
        key: &str,
        ttl: Duration,
        start: Timestamp,
    ) -> StoreResult<String> {
        self.presign_put(bucket, key, ttl, start).await
    }

    /// Starts a multipart upload and returns its upload id.
    async fn create_multipart(&self, bucket: &str, key: &str) -> StoreResult<String>;

    /// [`create_multipart`](Self::create_multipart) for an object that is to be stored with
    /// `content_type` (the move's restore). The default ignores the type; the stores that keep
    /// one override it.
    async fn create_multipart_typed(
        &self,
        bucket: &str,
        key: &str,
        content_type: &str,
    ) -> StoreResult<String> {
        let _ = content_type;
        self.create_multipart(bucket, key).await
    }

    /// Uploads part `n` (from 1) of a multipart upload from memory and returns its ETag,
    /// quotes included. [`StoreError::NoSuchUpload`] when the upload id is unknown.
    async fn upload_part(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        n: u32,
        bytes: Bytes,
    ) -> StoreResult<String>;

    /// A presigned PUT of part `n` (from 1) of a multipart upload.
    async fn presign_part(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        n: u32,
        ttl: Duration,
        start: Timestamp,
    ) -> StoreResult<String>;

    /// Every part uploaded so far, ordered by number. [`StoreError::NoSuchUpload`] when the
    /// upload id is unknown.
    async fn list_parts(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
    ) -> StoreResult<Vec<StoredPart>>;

    /// Assembles the object from `parts`. [`StoreError::NoSuchUpload`] when the upload id is
    /// unknown (aborted, or already completed).
    async fn complete_multipart(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        parts: &[CompletedPart],
    ) -> StoreResult<()>;

    /// Aborts a multipart upload. An unknown upload id counts as aborted.
    async fn abort_multipart(&self, bucket: &str, key: &str, upload_id: &str) -> StoreResult<()>;

    /// Size and ETag of an object; `None` when it does not exist.
    async fn head(&self, bucket: &str, key: &str) -> StoreResult<Option<ObjectHead>>;

    /// Copies `from` to `to` within `bucket` only if the source still has ETag `if_match_etag`
    /// ([`StoreError::PreconditionFailed`] otherwise, [`StoreError::NotFound`] when the source
    /// is missing).
    async fn copy(
        &self,
        bucket: &str,
        from: &str,
        to: &str,
        if_match_etag: &str,
    ) -> StoreResult<()>;

    /// The bytes `range` of an object (clamped to its size).
    async fn read_range(&self, bucket: &str, key: &str, range: Range<u64>) -> StoreResult<Vec<u8>>;

    /// The SHA-256 of the whole object, streamed.
    async fn sha256(&self, bucket: &str, key: &str) -> StoreResult<[u8; 32]>;

    /// The object, or `range` of it (end exclusive; the caller keeps it within the object),
    /// as a stream, so that memory stays bounded by one chunk. [`StoreError::NotFound`] when the
    /// object does not exist. The stream has no time limit of its own.
    async fn get_stream(
        &self,
        bucket: &str,
        key: &str,
        range: Option<Range<u64>>,
    ) -> StoreResult<ObjectStream>;

    /// A presigned GET whose response carries the given `Content-Type` and
    /// `Content-Disposition`.
    async fn presign_get(
        &self,
        bucket: &str,
        key: &str,
        ttl: Duration,
        start: Timestamp,
        response_content_type: &str,
        response_content_disposition: &str,
    ) -> StoreResult<String>;

    /// Deletes every version and delete marker of a key and returns how many it deleted. A
    /// missing key counts as deleted (0).
    async fn delete_all_versions(&self, bucket: &str, key: &str) -> StoreResult<u64>;

    /// Every key under `prefix` that has any version or delete marker, sorted.
    async fn list_keys(&self, bucket: &str, prefix: &str) -> StoreResult<Vec<String>>;

    /// Every object under `prefix` with its size, sorted by key (the move's inventory and its
    /// estimate, OV4f plan D4). The default asks for each key's size; stores list sizes in one
    /// pass where they can.
    async fn list_objects(&self, bucket: &str, prefix: &str) -> StoreResult<Vec<ObjectEntry>> {
        let mut out = Vec::new();
        for key in self.list_keys(bucket, prefix).await? {
            if let Some(head) = self.head(bucket, &key).await? {
                out.push(ObjectEntry {
                    key,
                    size: head.size,
                });
            }
        }
        Ok(out)
    }

    /// Creates the bucket when it is missing and sets CORS and the two lifecycle rules.
    /// Idempotent.
    async fn ensure_bucket(&self, bucket: &str, setup: &BucketSetup) -> StoreResult<()>;

    /// Creates a private log bucket with no CORS and one lifecycle rule expiring every
    /// object after `expire_after_days` (1..=i32::MAX). Idempotent; separate from attachments.
    async fn ensure_expiring_bucket(&self, bucket: &str, expire_after_days: u32)
    -> StoreResult<()>;
}

/// Deletes every version of `key`, or, when `key` ends in `/` (a media bundle's prefix), of every
/// key under it. Returns how many versions it deleted.
///
/// # Errors
/// The first store failure; keys deleted before it stay deleted and a repeat finishes the rest.
pub async fn delete_key_or_prefix(
    store: &dyn ObjectStore,
    bucket: &str,
    key: &str,
) -> StoreResult<u64> {
    if !key.ends_with('/') {
        return store.delete_all_versions(bucket, key).await;
    }
    let mut deleted = 0;
    for under in store.list_keys(bucket, key).await? {
        deleted += store.delete_all_versions(bucket, &under).await?;
    }
    Ok(deleted)
}

fn expiry_days(days: u32) -> StoreResult<i32> {
    i32::try_from(days)
        .ok()
        .filter(|days| *days > 0)
        .ok_or_else(|| StoreError::Other("lifecycle days out of range".into()))
}

/// The store of an environment without `[files.s3]`: every call fails with
/// [`StoreError::Unavailable`], and the service answers `Unavailable` for every operation.
#[derive(Debug, Clone, Copy, Default)]
pub struct UnavailableStore;

fn not_configured<T>() -> StoreResult<T> {
    Err(StoreError::Unavailable(
        "no object store is configured".to_owned(),
    ))
}

#[async_trait]
impl ObjectStore for UnavailableStore {
    fn is_available(&self) -> bool {
        false
    }

    async fn put_object(&self, _: &str, _: &str, _: &str, _: Vec<u8>) -> StoreResult<()> {
        not_configured()
    }

    async fn put_object_with_cache_control(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: Vec<u8>,
    ) -> StoreResult<()> {
        not_configured()
    }

    async fn presign_put(
        &self,
        _: &str,
        _: &str,
        _: Duration,
        _: Timestamp,
    ) -> StoreResult<String> {
        not_configured()
    }

    async fn create_multipart(&self, _: &str, _: &str) -> StoreResult<String> {
        not_configured()
    }

    async fn upload_part(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: u32,
        _: Bytes,
    ) -> StoreResult<String> {
        not_configured()
    }

    async fn presign_part(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: u32,
        _: Duration,
        _: Timestamp,
    ) -> StoreResult<String> {
        not_configured()
    }

    async fn list_parts(&self, _: &str, _: &str, _: &str) -> StoreResult<Vec<StoredPart>> {
        not_configured()
    }

    async fn complete_multipart(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &[CompletedPart],
    ) -> StoreResult<()> {
        not_configured()
    }

    async fn abort_multipart(&self, _: &str, _: &str, _: &str) -> StoreResult<()> {
        not_configured()
    }

    async fn head(&self, _: &str, _: &str) -> StoreResult<Option<ObjectHead>> {
        not_configured()
    }

    async fn copy(&self, _: &str, _: &str, _: &str, _: &str) -> StoreResult<()> {
        not_configured()
    }

    async fn read_range(&self, _: &str, _: &str, _: Range<u64>) -> StoreResult<Vec<u8>> {
        not_configured()
    }

    async fn sha256(&self, _: &str, _: &str) -> StoreResult<[u8; 32]> {
        not_configured()
    }

    async fn get_stream(
        &self,
        _: &str,
        _: &str,
        _: Option<Range<u64>>,
    ) -> StoreResult<ObjectStream> {
        not_configured()
    }

    async fn presign_get(
        &self,
        _: &str,
        _: &str,
        _: Duration,
        _: Timestamp,
        _: &str,
        _: &str,
    ) -> StoreResult<String> {
        not_configured()
    }

    async fn delete_all_versions(&self, _: &str, _: &str) -> StoreResult<u64> {
        not_configured()
    }

    async fn list_keys(&self, _: &str, _: &str) -> StoreResult<Vec<String>> {
        not_configured()
    }

    async fn ensure_bucket(&self, _: &str, _: &BucketSetup) -> StoreResult<()> {
        not_configured()
    }

    async fn ensure_expiring_bucket(&self, _: &str, _: u32) -> StoreResult<()> {
        not_configured()
    }
}

/// Creates the buckets of a files configuration: `<prefix>-files` as `setup` says and
/// `<prefix>-media` with incomplete multipart uploads aborted after one day (the media bucket
/// holds server-side ingests, which no client resumes). Idempotent.
///
/// # Errors
/// The first store failure.
pub async fn ensure_buckets(
    store: &dyn ObjectStore,
    config: &crate::config::FilesConfig,
    setup: &BucketSetup,
) -> StoreResult<()> {
    store.ensure_bucket(&config.bucket(), setup).await?;
    let media = BucketSetup {
        abort_incomplete_after_days: 1,
        ..setup.clone()
    };
    store.ensure_bucket(&config.media_bucket(), &media).await
}
