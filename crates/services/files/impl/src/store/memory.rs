//! [`MemoryStore`]: an in-memory [`ObjectStore`] for tests (feature `testing`).
//!
//! It models what the service's tests need and Garage cannot give them:
//!
//! * optional **versioning** with delete markers (`MemoryStore::versioned`), so erasure can be
//!   proven to remove every version;
//! * **hooks** that run test code at a chosen point of an operation, after the operation read
//!   its input and before it writes (see [`HookPoint`]), so races can be staged exactly;
//! * a switch that makes deletes **fail**;
//! * a part that **lands after an abort** (S3 lets an in-flight part upload succeed).
//!
//! Presigned URLs are `memory://` strings carrying the same query parameters S3's carry; the
//! test writes the bytes with [`MemoryStore::put_object`] and [`MemoryStore::put_part`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::future::BoxFuture;
use sha2::{Digest, Sha256};
use wrapt_core::Timestamp;
use wrapt_files_api::CompletedPart;

use super::{
    BucketSetup, ObjectHead, ObjectStore, ObjectStream, StoreError, StoreResult, StoredPart,
};

/// Where a hook runs. Hooks get `(bucket, key)` and run with no lock held, so they may call the
/// store (including its `put_object`) or wait for the test.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HookPoint {
    /// In [`ObjectStore::copy`], after the source was read and checked and before the
    /// destination is written. The key is the source key.
    CopyAfterRead,
    /// In [`ObjectStore::head`], after the answer was computed and before it is returned. The
    /// key is the head's key.
    HeadAfter,
    /// In [`ObjectStore::abort_multipart`], after the upload was aborted and before the call
    /// returns. The key is the upload's key.
    AbortAfter,
    /// In [`ObjectStore::delete_all_versions`], after the versions were deleted (or the call was
    /// made to fail) and before the call returns. The key is the deleted key.
    DeleteAfter,
    /// In [`ObjectStore::list_keys`], after the listing was computed and before it is returned.
    /// The key is the prefix.
    ListAfter,
    /// In [`ObjectStore::read_range`], after the bytes were read and before they are returned.
    /// The key is the read key.
    ReadAfter,
    /// In [`ObjectStore::create_multipart`], after the upload was created and before its id is
    /// returned. The key is the upload's key.
    CreateMultipartAfter,
}

type Hook = Arc<dyn Fn(&str, &str) -> BoxFuture<'static, ()> + Send + Sync>;

#[derive(Debug, Clone)]
struct Version {
    /// `None` is a delete marker.
    data: Option<Vec<u8>>,
}

#[derive(Debug, Default)]
struct Upload {
    bucket: String,
    key: String,
    content_type: Option<String>,
    parts: BTreeMap<u32, (Vec<u8>, String)>,
}

#[derive(Default)]
struct State {
    versioning: bool,
    objects: HashMap<(String, String), Vec<Version>>,
    uploads: HashMap<String, Upload>,
    aborted: HashMap<String, (String, String)>,
    allow_part_after_abort: bool,
    fail_deletes: bool,
    lose_delete_acks: bool,
    fail_delete_once: BTreeSet<(String, String)>,
    /// Substrings of keys: the next `put_object` of a matching key fails once.
    fail_put_once: Vec<String>,
    /// Buckets that do not exist: listing them answers [`StoreError::NotFound`], as S3 does.
    missing_buckets: Vec<String>,
    /// `(bucket, key)` of every successful trait-level `put_object`, in order.
    put_log: Vec<(String, String)>,
    next_id: u64,
    setups: HashMap<String, BucketSetup>,
    expiry_days: HashMap<String, u32>,
    cache_controls: HashMap<(String, String), String>,
    /// The content type of the objects a trait-level write gave one.
    content_types: HashMap<(String, String), String>,
    /// `(key, part number, length)` of every `upload_part` call, in order.
    part_log: Vec<(String, u32, usize)>,
}

/// The in-memory store. Cheap to clone through an `Arc`.
#[derive(Default)]
pub struct MemoryStore {
    state: Mutex<State>,
    hooks: Mutex<HashMap<HookPoint, Hook>>,
}

impl std::fmt::Debug for MemoryStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryStore").finish_non_exhaustive()
    }
}

fn etag_of(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let hex: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
    format!("\"{hex}\"")
}

/// Percent-encodes everything but unreserved characters and `/`.
fn pct(s: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn presigned(
    bucket: &str,
    key: &str,
    ttl: Duration,
    start: Timestamp,
    extra: &[(&str, String)],
) -> String {
    let mut url = format!(
        "memory://{bucket}/{key}?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Date={}&X-Amz-Expires={}\
         &X-Amz-Signature=memory",
        start.as_jiff().strftime("%Y%m%dT%H%M%SZ"),
        ttl.as_secs()
    );
    for (name, value) in extra {
        url.push('&');
        url.push_str(name);
        url.push('=');
        url.push_str(&pct(value));
    }
    url
}

impl State {
    fn current(&self, bucket: &str, key: &str) -> Option<&Vec<u8>> {
        self.objects
            .get(&(bucket.to_owned(), key.to_owned()))
            .and_then(|versions| versions.last())
            .and_then(|v| v.data.as_ref())
    }

    fn put(&mut self, bucket: &str, key: &str, data: Option<Vec<u8>>) {
        self.cache_controls
            .remove(&(bucket.to_owned(), key.to_owned()));
        self.content_types
            .remove(&(bucket.to_owned(), key.to_owned()));
        let version = Version { data };
        let versions = self
            .objects
            .entry((bucket.to_owned(), key.to_owned()))
            .or_default();
        if self.versioning {
            versions.push(version);
        } else {
            *versions = vec![version];
        }
    }
}

impl MemoryStore {
    /// A store without versioning (like Garage).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A store with bucket versioning on: writes add versions, deletes add delete markers.
    #[must_use]
    pub fn versioned() -> Self {
        let store = Self::default();
        store.lock().versioning = true;
        store
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Writes an object (a new version when versioned).
    pub fn put_object(&self, bucket: &str, key: &str, data: Vec<u8>) {
        self.lock().put(bucket, key, Some(data));
    }

    /// The current bytes of an object, `None` when absent or hidden by a delete marker.
    #[must_use]
    pub fn get_object(&self, bucket: &str, key: &str) -> Option<Vec<u8>> {
        self.lock().current(bucket, key).cloned()
    }

    /// What `DeleteObject` without a version id does: a delete marker when versioned, removal
    /// otherwise.
    pub fn delete_object(&self, bucket: &str, key: &str) {
        let mut state = self.lock();
        if state.versioning {
            state.put(bucket, key, None);
        } else {
            state.objects.remove(&(bucket.to_owned(), key.to_owned()));
        }
    }

    /// How many versions and delete markers a key has.
    #[must_use]
    pub fn version_count(&self, bucket: &str, key: &str) -> usize {
        self.lock()
            .objects
            .get(&(bucket.to_owned(), key.to_owned()))
            .map_or(0, Vec::len)
    }

    /// Every key of a bucket that has any version, sorted.
    #[must_use]
    pub fn keys(&self, bucket: &str) -> Vec<String> {
        let state = self.lock();
        let set: BTreeSet<&String> = state
            .objects
            .iter()
            .filter(|((b, _), v)| b == bucket && !v.is_empty())
            .map(|((_, k), _)| k)
            .collect();
        set.into_iter().cloned().collect()
    }

    /// Uploads a part, as a client PUTting to a presigned part URL would; returns its ETag.
    ///
    /// # Errors
    /// [`StoreError::NoSuchUpload`] when the upload id is unknown, unless
    /// [`allow_part_after_abort`](Self::allow_part_after_abort) is armed and the upload was
    /// aborted: then the part lands and the upload is back.
    pub fn put_part(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        n: u32,
        data: Vec<u8>,
    ) -> StoreResult<String> {
        let mut state = self.lock();
        if !state.uploads.contains_key(upload_id) {
            let late = state.allow_part_after_abort && state.aborted.contains_key(upload_id);
            if !late {
                return Err(StoreError::NoSuchUpload);
            }
            state.allow_part_after_abort = false;
            state.aborted.remove(upload_id);
            state.uploads.insert(
                upload_id.to_owned(),
                Upload {
                    bucket: bucket.to_owned(),
                    key: key.to_owned(),
                    content_type: None,
                    parts: BTreeMap::new(),
                },
            );
        }
        let etag = etag_of(&data);
        let upload = state
            .uploads
            .get_mut(upload_id)
            .ok_or(StoreError::NoSuchUpload)?;
        upload.parts.insert(n, (data, etag.clone()));
        Ok(etag)
    }

    /// `(key, part number, length)` of every [`ObjectStore::upload_part`] call so far.
    #[must_use]
    pub fn part_log(&self) -> Vec<(String, u32, usize)> {
        self.lock().part_log.clone()
    }

    /// Whether a multipart upload is open (created, neither completed nor aborted).
    #[must_use]
    pub fn open_uploads(&self) -> usize {
        self.lock().uploads.len()
    }

    /// Arms one late part: the next [`put_part`](Self::put_part) to an aborted upload succeeds
    /// and brings the upload back (S3 lets a part upload in progress finish after an abort).
    pub fn allow_part_after_abort(&self) {
        self.lock().allow_part_after_abort = true;
    }

    /// Makes `delete_all_versions` fail with [`StoreError::Unavailable`] (and keep the data).
    pub fn fail_deletes(&self, fail: bool) {
        self.lock().fail_deletes = fail;
    }

    /// Makes `delete_all_versions` delete and then fail with [`StoreError::Unavailable`]: the
    /// store did the work and the caller never learned it (a crash after the delete).
    pub fn lose_delete_acks(&self, lose: bool) {
        self.lock().lose_delete_acks = lose;
    }

    /// Makes the next `delete_all_versions` of `bucket`/`key` (and only that one) fail with
    /// [`StoreError::Unavailable`], keeping the data. Other keys are unaffected.
    pub fn fail_delete_once(&self, bucket: &str, key: &str) {
        self.lock()
            .fail_delete_once
            .insert((bucket.to_owned(), key.to_owned()));
    }

    /// Makes listing `bucket` fail with [`StoreError::NotFound`] (S3's `NoSuchBucket`): the bucket
    /// was never created.
    pub fn missing_bucket(&self, bucket: &str) {
        self.lock().missing_buckets.push(bucket.to_owned());
    }

    /// The `(bucket, key)` of every successful trait-level `put_object`, in order.
    #[must_use]
    pub fn put_log(&self) -> Vec<(String, String)> {
        self.lock().put_log.clone()
    }

    /// Makes the next trait-level `put_object` whose key contains `needle` fail with
    /// [`StoreError::Unavailable`], once, writing nothing.
    pub fn fail_put_once(&self, needle: &str) {
        self.lock().fail_put_once.push(needle.to_owned());
    }

    /// Registers a hook at `point`, replacing the previous one there.
    pub fn on<F>(&self, point: HookPoint, hook: F)
    where
        F: Fn(&str, &str) -> BoxFuture<'static, ()> + Send + Sync + 'static,
    {
        self.hooks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(point, Arc::new(hook));
    }

    /// Removes every hook.
    pub fn clear_hooks(&self) {
        self.hooks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    /// What [`ObjectStore::ensure_bucket`] last set for a bucket.
    #[must_use]
    pub fn bucket_setup(&self, bucket: &str) -> Option<BucketSetup> {
        self.lock().setups.get(bucket).cloned()
    }

    /// The `Cache-Control` the object was last written with by
    /// [`ObjectStore::put_object_with_cache_control`]; `None` when it was written without one.
    #[must_use]
    pub fn cache_control(&self, bucket: &str, key: &str) -> Option<String> {
        self.lock()
            .cache_controls
            .get(&(bucket.to_owned(), key.to_owned()))
            .cloned()
    }

    /// The whole-bucket retention recorded by [`ObjectStore::ensure_expiring_bucket`].
    #[must_use]
    pub fn bucket_expiry_days(&self, bucket: &str) -> Option<u32> {
        self.lock().expiry_days.get(bucket).copied()
    }

    async fn run_hook(&self, point: HookPoint, bucket: &str, key: &str) {
        let hook = self
            .hooks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&point)
            .cloned();
        if let Some(hook) = hook {
            hook(bucket, key).await;
        }
    }
}

#[async_trait]
impl ObjectStore for MemoryStore {
    async fn put_object(
        &self,
        bucket: &str,
        key: &str,
        content_type: &str,
        bytes: Vec<u8>,
    ) -> StoreResult<()> {
        let mut state = self.lock();
        if let Some(at) = state
            .fail_put_once
            .iter()
            .position(|n| key.contains(n.as_str()))
        {
            state.fail_put_once.remove(at);
            return Err(StoreError::Unavailable("scripted put failure".to_owned()));
        }
        state.put(bucket, key, Some(bytes));
        state
            .content_types
            .insert((bucket.to_owned(), key.to_owned()), content_type.to_owned());
        state.put_log.push((bucket.to_owned(), key.to_owned()));
        Ok(())
    }

    async fn put_object_with_cache_control(
        &self,
        bucket: &str,
        key: &str,
        content_type: &str,
        cache_control: &str,
        bytes: Vec<u8>,
    ) -> StoreResult<()> {
        let mut state = self.lock();
        state.put(bucket, key, Some(bytes));
        state
            .content_types
            .insert((bucket.to_owned(), key.to_owned()), content_type.to_owned());
        state.cache_controls.insert(
            (bucket.to_owned(), key.to_owned()),
            cache_control.to_owned(),
        );
        Ok(())
    }

    async fn presign_put(
        &self,
        bucket: &str,
        key: &str,
        ttl: Duration,
        start: Timestamp,
    ) -> StoreResult<String> {
        Ok(presigned(bucket, key, ttl, start, &[]))
    }

    async fn create_multipart(&self, bucket: &str, key: &str) -> StoreResult<String> {
        self.create_multipart_typed(bucket, key, "").await
    }

    async fn create_multipart_typed(
        &self,
        bucket: &str,
        key: &str,
        content_type: &str,
    ) -> StoreResult<String> {
        let id = {
            let mut state = self.lock();
            state.next_id += 1;
            let id = format!("mpu-{}", state.next_id);
            state.uploads.insert(
                id.clone(),
                Upload {
                    bucket: bucket.to_owned(),
                    key: key.to_owned(),
                    content_type: Some(content_type.to_owned()).filter(|t| !t.is_empty()),
                    parts: BTreeMap::new(),
                },
            );
            id
        };
        self.run_hook(HookPoint::CreateMultipartAfter, bucket, key)
            .await;
        Ok(id)
    }

    async fn upload_part(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        n: u32,
        bytes: Bytes,
    ) -> StoreResult<String> {
        self.lock().part_log.push((key.to_owned(), n, bytes.len()));
        self.put_part(bucket, key, upload_id, n, bytes.to_vec())
    }

    async fn presign_part(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        n: u32,
        ttl: Duration,
        start: Timestamp,
    ) -> StoreResult<String> {
        Ok(presigned(
            bucket,
            key,
            ttl,
            start,
            &[
                ("partNumber", n.to_string()),
                ("uploadId", upload_id.to_owned()),
            ],
        ))
    }

    async fn list_parts(
        &self,
        _bucket: &str,
        _key: &str,
        upload_id: &str,
    ) -> StoreResult<Vec<StoredPart>> {
        let state = self.lock();
        let upload = state
            .uploads
            .get(upload_id)
            .ok_or(StoreError::NoSuchUpload)?;
        Ok(upload
            .parts
            .iter()
            .map(|(n, (data, etag))| StoredPart {
                n: *n,
                etag: etag.clone(),
                size: data.len() as u64,
            })
            .collect())
    }

    async fn complete_multipart(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        parts: &[CompletedPart],
    ) -> StoreResult<()> {
        let mut state = self.lock();
        let upload = state
            .uploads
            .get(upload_id)
            .ok_or(StoreError::NoSuchUpload)?;
        let mut data = Vec::new();
        for part in parts {
            match upload.parts.get(&part.n) {
                Some((bytes, etag)) if *etag == part.etag => data.extend_from_slice(bytes),
                _ => return Err(StoreError::Other(format!("InvalidPart {}", part.n))),
            }
        }
        let (upload_bucket, upload_key) = (upload.bucket.clone(), upload.key.clone());
        let content_type = upload.content_type.clone();
        state.uploads.remove(upload_id);
        state.put(&upload_bucket, &upload_key, Some(data));
        if let Some(content_type) = content_type {
            state
                .content_types
                .insert((upload_bucket.clone(), upload_key.clone()), content_type);
        }
        debug_assert!(upload_bucket == bucket && upload_key == key);
        Ok(())
    }

    async fn abort_multipart(&self, bucket: &str, key: &str, upload_id: &str) -> StoreResult<()> {
        {
            let mut state = self.lock();
            if let Some(upload) = state.uploads.remove(upload_id) {
                state
                    .aborted
                    .insert(upload_id.to_owned(), (upload.bucket, upload.key));
            }
        }
        self.run_hook(HookPoint::AbortAfter, bucket, key).await;
        Ok(())
    }

    async fn head(&self, bucket: &str, key: &str) -> StoreResult<Option<ObjectHead>> {
        let answer = {
            let state = self.lock();
            state.current(bucket, key).map(|data| ObjectHead {
                size: data.len() as u64,
                etag: etag_of(data),
                content_type: state
                    .content_types
                    .get(&(bucket.to_owned(), key.to_owned()))
                    .cloned(),
            })
        };
        self.run_hook(HookPoint::HeadAfter, bucket, key).await;
        Ok(answer)
    }

    async fn copy(
        &self,
        bucket: &str,
        from: &str,
        to: &str,
        if_match_etag: &str,
    ) -> StoreResult<()> {
        let data = {
            let state = self.lock();
            let data = state.current(bucket, from).ok_or(StoreError::NotFound)?;
            if etag_of(data) != if_match_etag {
                return Err(StoreError::PreconditionFailed);
            }
            data.clone()
        };
        self.run_hook(HookPoint::CopyAfterRead, bucket, from).await;
        self.lock().put(bucket, to, Some(data));
        Ok(())
    }

    async fn read_range(&self, bucket: &str, key: &str, range: Range<u64>) -> StoreResult<Vec<u8>> {
        let bytes = {
            let state = self.lock();
            let data = state.current(bucket, key).ok_or(StoreError::NotFound)?;
            let len = data.len() as u64;
            let start = usize::try_from(range.start.min(len)).unwrap_or(usize::MAX);
            let end = usize::try_from(range.end.min(len)).unwrap_or(usize::MAX);
            if start >= end {
                Vec::new()
            } else {
                data[start..end].to_vec()
            }
        };
        self.run_hook(HookPoint::ReadAfter, bucket, key).await;
        Ok(bytes)
    }

    async fn get_stream(
        &self,
        bucket: &str,
        key: &str,
        range: Option<Range<u64>>,
    ) -> StoreResult<ObjectStream> {
        let (total, bytes) = {
            let state = self.lock();
            let data = state.current(bucket, key).ok_or(StoreError::NotFound)?;
            let len = data.len() as u64;
            let (start, end) = range.map_or((0, len), |r| (r.start.min(len), r.end.min(len)));
            let start = usize::try_from(start).unwrap_or(usize::MAX);
            let end = usize::try_from(end).unwrap_or(usize::MAX);
            (len, data[start.min(end)..end].to_vec())
        };
        // Small chunks, as a network body arrives, so consumers are tested across chunk edges.
        let chunks: Vec<StoreResult<Bytes>> = bytes
            .chunks(8 * 1024)
            .map(|c| Ok(Bytes::copy_from_slice(c)))
            .collect();
        Ok(ObjectStream {
            total,
            body: Box::pin(futures_util::stream::iter(chunks)),
        })
    }

    async fn sha256(&self, bucket: &str, key: &str) -> StoreResult<[u8; 32]> {
        let state = self.lock();
        let data = state.current(bucket, key).ok_or(StoreError::NotFound)?;
        Ok(Sha256::digest(data).into())
    }

    async fn presign_get(
        &self,
        bucket: &str,
        key: &str,
        ttl: Duration,
        start: Timestamp,
        response_content_type: &str,
        response_content_disposition: &str,
    ) -> StoreResult<String> {
        Ok(presigned(
            bucket,
            key,
            ttl,
            start,
            &[
                ("response-content-type", response_content_type.to_owned()),
                (
                    "response-content-disposition",
                    response_content_disposition.to_owned(),
                ),
            ],
        ))
    }

    async fn delete_all_versions(&self, bucket: &str, key: &str) -> StoreResult<u64> {
        let (removed, lost) = {
            let mut state = self.lock();
            if state.fail_deletes {
                return Err(StoreError::Unavailable("deletes are failing".to_owned()));
            }
            if state
                .fail_delete_once
                .remove(&(bucket.to_owned(), key.to_owned()))
            {
                return Err(StoreError::Unavailable("this delete fails once".to_owned()));
            }
            let removed = state
                .objects
                .remove(&(bucket.to_owned(), key.to_owned()))
                .map_or(0, |versions| versions.len());
            (removed, state.lose_delete_acks)
        };
        self.run_hook(HookPoint::DeleteAfter, bucket, key).await;
        if lost {
            return Err(StoreError::Unavailable(
                "the answer to a delete was lost".to_owned(),
            ));
        }
        Ok(removed as u64)
    }

    async fn list_keys(&self, bucket: &str, prefix: &str) -> StoreResult<Vec<String>> {
        if self.lock().missing_buckets.iter().any(|b| b == bucket) {
            return Err(StoreError::NotFound);
        }
        let listed = self
            .keys(bucket)
            .into_iter()
            .filter(|k| k.starts_with(prefix))
            .collect();
        self.run_hook(HookPoint::ListAfter, bucket, prefix).await;
        Ok(listed)
    }

    async fn ensure_bucket(&self, bucket: &str, setup: &BucketSetup) -> StoreResult<()> {
        self.lock().setups.insert(bucket.to_owned(), setup.clone());
        Ok(())
    }

    async fn ensure_expiring_bucket(
        &self,
        bucket: &str,
        expire_after_days: u32,
    ) -> StoreResult<()> {
        super::expiry_days(expire_after_days)?;
        let mut state = self.lock();
        state.setups.remove(bucket);
        state
            .expiry_days
            .insert(bucket.to_owned(), expire_after_days);
        Ok(())
    }
}
