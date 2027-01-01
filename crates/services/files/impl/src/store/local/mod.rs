//! The local-disk object store (OS3c plan D1 to D6): [`LocalDiskStore`] implements
//! [`ObjectStore`] over a directory. The blob router and the sweep come with later tasks; the
//! methods marked "for the blob server" are what that router calls.
//!
//! Layout (D1): `<bucket>/objects/<h2>/<h>.json` is the record of a key (`h` is the hex SHA-256
//! of the key), `<h>.<generation>.bin` its bytes; `<bucket>/uploads/<id>/` multipart state,
//! `<bucket>/tmp/` in-flight writes, `<bucket>/bucket.json` the bucket setup. A key never
//! becomes a path.
pub mod blob;
pub(crate) mod paths;
pub(crate) mod sign;
pub mod sweep;

use std::fmt;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::StreamExt as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::fs;
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _, AsyncWriteExt as _};
use wrapt_core::Timestamp;
use wrapt_core::time::{Clock, SystemClock};
use wrapt_files_api::CompletedPart;

use self::paths::{hex, object_hash, validate_bucket, validate_key, validate_prefix};
use self::sign::{BlobClaims, Signer, load_or_create_key};
use super::{
    BucketSetup, ByteStream, ObjectEntry, ObjectHead, ObjectStore, ObjectStream, StoreError,
    StoreResult, StoredPart, expiry_days,
};
use crate::config::LocalConfig;

const CHUNK: usize = 256 * 1024;
const MAX_PARTS: u32 = 10_000;
const DEFAULT_CONTENT_TYPE: &str = "application/octet-stream";

/// The record of a stored object (plan D1): everything but its bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectRecord {
    /// The key.
    pub key: String,
    /// The generation of the bytes file this record commits.
    pub generation: String,
    /// Size in bytes.
    pub size: u64,
    /// The ETag, quotes included.
    pub etag: String,
    /// The content type the object was written with.
    pub content_type: String,
    /// The `Cache-Control` it was written with.
    #[serde(default)]
    pub cache_control: Option<String>,
}

/// The setup of a bucket, as `bucket.json` stores it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BucketMeta {
    /// The app origin browsers PUT from.
    #[serde(default)]
    pub cors_origin: Option<String>,
    /// Abort incomplete multipart uploads after this many days.
    #[serde(default)]
    pub abort_incomplete_after_days: Option<u32>,
    /// Expire objects under `incoming/` after this many days.
    #[serde(default)]
    pub staging_expire_after_days: Option<u32>,
    /// Expire every object after this many days (an expiring bucket).
    #[serde(default)]
    pub expire_after_days: Option<u32>,
}

/// What a signed blob URL allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlobOp {
    /// Read an object.
    Get,
    /// Write an object.
    Put,
    /// Write one part of a multipart upload.
    Part,
}

impl BlobOp {
    /// The `op` query value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "get",
            Self::Put => "put",
            Self::Part => "part",
        }
    }

    /// Parses the `op` query value.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "get" => Some(Self::Get),
            "put" => Some(Self::Put),
            "part" => Some(Self::Part),
            _ => None,
        }
    }
}

/// The signed query parameters of a blob URL (everything but `op`).
#[derive(Debug, Clone, Copy)]
pub struct SignedQuery<'a> {
    /// `exp`, Unix seconds.
    pub exp: i64,
    /// `ct`, the response content type (`get`).
    pub ct: Option<&'a str>,
    /// `cd`, the response content disposition (`get`).
    pub cd: Option<&'a str>,
    /// `uploadId` (`part`).
    pub upload_id: Option<&'a str>,
    /// `partNumber` (`part`).
    pub part: Option<u32>,
    /// `sig`.
    pub sig: &'a str,
}

/// Why a blob URL was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlobDenied {
    /// The URL does not parse.
    Malformed,
    /// The bucket or key is not valid (decoded once).
    InvalidKey,
    /// Bad signature or expired.
    Forbidden,
}

/// A blob URL that verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedBlob {
    /// The operation.
    pub op: BlobOp,
    /// The bucket.
    pub bucket: String,
    /// The key.
    pub key: String,
    /// The signed response content type.
    pub ct: Option<String>,
    /// The signed response content disposition.
    pub cd: Option<String>,
    /// The upload id (`part`).
    pub upload_id: Option<String>,
    /// The part number (`part`).
    pub part: Option<u32>,
}

/// An object opened for reading: its record and the (range of the) bytes.
pub struct OpenedObject {
    /// The record.
    pub record: ObjectRecord,
    /// The bytes; `total` is the size of the whole object.
    pub stream: ObjectStream,
}

/// An object pinned by an open file handle (see [`LocalDiskStore::open_pinned`]).
pub struct PinnedObject {
    /// The record of the pinned generation.
    pub record: ObjectRecord,
    file: fs::File,
}

impl PinnedObject {
    /// The bytes of `range` (clamped), read from the pinned generation.
    ///
    /// # Errors
    /// The file cannot be positioned.
    pub async fn into_opened(self, range: Option<Range<u64>>) -> StoreResult<OpenedObject> {
        let Self { record, mut file } = self;
        let total = record.size;
        let (start, end) = match range {
            Some(ref r) => (r.start.min(total), r.end.min(total)),
            None => (0, total),
        };
        let len = end.saturating_sub(start);
        if start > 0 && len > 0 {
            file.seek(io::SeekFrom::Start(start))
                .await
                .map_err(|e| io_err(&e))?;
        }
        Ok(OpenedObject {
            record,
            stream: ObjectStream {
                total,
                body: file_stream(file, len),
            },
        })
    }
}

impl fmt::Debug for OpenedObject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenedObject")
            .field("record", &self.record)
            .finish_non_exhaustive()
    }
}

/// A fault-injection and observation seam for tests: make directory syncs or byte removals
/// fail, and see which directories were synced. It does nothing unless a test sets it.
#[derive(Debug, Default)]
pub struct StoreFaults {
    fail_sync: AtomicBool,
    fail_remove: AtomicBool,
    synced: std::sync::Mutex<Vec<PathBuf>>,
}

impl StoreFaults {
    /// While `on`, every directory sync fails.
    pub fn set_fail_sync(&self, on: bool) {
        self.fail_sync.store(on, Ordering::SeqCst);
    }

    /// While `on`, every removal of object bytes fails.
    pub fn set_fail_remove(&self, on: bool) {
        self.fail_remove.store(on, Ordering::SeqCst);
    }

    /// The directories synced so far, in order.
    #[must_use]
    pub fn synced(&self) -> Vec<PathBuf> {
        self.synced.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

/// An object store over a local directory (plan D1 to D4).
pub struct LocalDiskStore {
    faults: Arc<StoreFaults>,
    root: PathBuf,
    signer: Signer,
    blob_origin: String,
    /// The blob listener, for a program on this machine.
    beside: String,
    app_origin: String,
    single_cap: AtomicU64,
    part_cap: AtomicU64,
}

impl fmt::Debug for LocalDiskStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalDiskStore")
            .field("blob_origin", &self.blob_origin)
            .finish_non_exhaustive()
    }
}

/// Where a program on this machine reaches a listener on `listen`.
fn on_this_machine(mut listen: std::net::SocketAddr) -> std::net::SocketAddr {
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
    if listen.ip().is_unspecified() {
        listen.set_ip(match listen {
            SocketAddr::V4(_) => Ipv4Addr::LOCALHOST.into(),
            SocketAddr::V6(_) => Ipv6Addr::LOCALHOST.into(),
        });
    }
    listen
}

fn io_err(e: &io::Error) -> StoreError {
    match e.kind() {
        io::ErrorKind::NotFound => StoreError::NotFound,
        kind => StoreError::Other(format!("local store io error: {kind}")),
    }
}

fn symlink_refused() -> StoreError {
    StoreError::Other("refused: symbolic link in the store".to_owned())
}

fn unix_seconds(ts: Timestamp) -> i64 {
    ts.as_jiff().as_second()
}

fn now_seconds() -> i64 {
    unix_seconds(SystemClock.now())
}

fn quoted_etag(digest: &[u8]) -> String {
    format!("\"{}\"", &hex(digest)[..32])
}

fn same_etag(a: &str, b: &str) -> bool {
    a.trim_matches('"')
        .eq_ignore_ascii_case(b.trim_matches('"'))
}

/// Percent-encodes everything but unreserved characters (and `/` when `keep_slash`).
fn pct(s: &str, keep_slash: bool) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'~')
            || (keep_slash && b == b'/')
        {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Decodes `%XX` once; `None` when the escapes are malformed or the result is not UTF-8.
fn pct_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = char::from(*bytes.get(i + 1)?).to_digit(16)?;
            let lo = char::from(*bytes.get(i + 2)?).to_digit(16)?;
            out.push(u8::try_from(hi * 16 + lo).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

async fn refuse_symlink(path: &Path) -> StoreResult<()> {
    match fs::symlink_metadata(path).await {
        Ok(m) if m.file_type().is_symlink() => Err(symlink_refused()),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_err(&e)),
    }
}

/// The record of one stored part (`<n>.json`); it is renamed into place last and is the commit
/// point of the part, naming the generation file `<n>.<generation>.part` it belongs to.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PartRecord {
    generation: String,
    etag: String,
    size: u64,
}

/// The pending-removal marker (`<h>.deleting`, a renamed record); `None` when there is none.
async fn read_marker(path: &Path) -> StoreResult<Option<ObjectRecord>> {
    match fs::read(path).await {
        Ok(b) => serde_json::from_slice(&b)
            .map(Some)
            .map_err(|_| StoreError::Other("corrupt deletion marker".to_owned())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err(&e)),
    }
}

fn no_such_upload(e: &io::Error) -> StoreError {
    match io_err(e) {
        StoreError::NotFound => StoreError::NoSuchUpload,
        other => other,
    }
}

async fn write_file_durably(path: &Path, bytes: &[u8]) -> StoreResult<()> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .await
        .map_err(|e| io_err(&e))?;
    let res = async {
        f.write_all(bytes).await?;
        f.flush().await?;
        f.sync_all().await
    }
    .await;
    if let Err(e) = res {
        let _ = fs::remove_file(path).await;
        return Err(io_err(&e));
    }
    Ok(())
}

fn file_stream(file: fs::File, len: u64) -> ByteStream {
    futures_util::stream::unfold((file, len), |(mut f, left)| async move {
        if left == 0 {
            return None;
        }
        let want = usize::try_from(left).map_or(CHUNK, |l| l.min(CHUNK));
        let mut buf = vec![0u8; want];
        match f.read(&mut buf).await {
            Ok(0) => Some((
                Err(StoreError::Other("object bytes are truncated".to_owned())),
                (f, 0),
            )),
            Ok(n) => {
                buf.truncate(n);
                Some((Ok(Bytes::from(buf)), (f, left - n as u64)))
            }
            Err(e) => Some((Err(io_err(&e)), (f, 0))),
        }
    })
    .boxed()
}

impl LocalDiskStore {
    /// Every object under `prefix` with its size, sorted by key.
    async fn list_entries(&self, bucket: &str, prefix: &str) -> StoreResult<Vec<(String, u64)>> {
        validate_prefix(prefix)?;
        let bdir = self.bucket_dir(bucket)?;
        refuse_symlink(&bdir).await?;
        let objects = bdir.join("objects");
        refuse_symlink(&objects).await?;
        let mut top = match fs::read_dir(&objects).await {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(io_err(&e)),
        };
        let mut keys = Vec::new();
        while let Some(h2) = top.next_entry().await.map_err(|e| io_err(&e))? {
            if !h2.file_type().await.is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let mut rd = fs::read_dir(h2.path()).await.map_err(|e| io_err(&e))?;
            while let Some(entry) = rd.next_entry().await.map_err(|e| io_err(&e))? {
                let name = entry.file_name();
                let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(".json")) else {
                    continue;
                };
                if !entry.file_type().await.is_ok_and(|t| t.is_file()) {
                    continue;
                }
                let Ok(bytes) = fs::read(entry.path()).await else {
                    continue;
                };
                let Ok(record) = serde_json::from_slice::<ObjectRecord>(&bytes) else {
                    continue;
                };
                if !record.key.starts_with(prefix) || object_hash(&record.key) != stem {
                    continue;
                }
                let bin = h2.path().join(format!("{stem}.{}.bin", record.generation));
                if fs::symlink_metadata(&bin).await.is_ok_and(|m| m.is_file()) {
                    keys.push((record.key, record.size));
                }
            }
        }
        keys.sort();
        Ok(keys)
    }

    /// Makes `dir` durable (its entries), failing loudly.
    async fn sync_dir(&self, dir: &Path) -> StoreResult<()> {
        if let Ok(mut g) = self.faults.synced.lock() {
            g.push(dir.to_path_buf());
        }
        if self.faults.fail_sync.load(Ordering::SeqCst) {
            return Err(StoreError::Unavailable("injected sync failure".to_owned()));
        }
        let d = fs::File::open(dir).await.map_err(|e| io_err(&e))?;
        d.sync_all().await.map_err(|e| io_err(&e))
    }

    /// Creates `dir` when missing (its parent must exist) and makes the new entry durable by
    /// syncing the parent.
    async fn ensure_dir(&self, dir: &Path) -> StoreResult<()> {
        match fs::symlink_metadata(dir).await {
            Ok(m) if m.file_type().is_symlink() => return Err(symlink_refused()),
            Ok(_) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_err(&e)),
        }
        match fs::create_dir(dir).await {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io_err(&e)),
        }
        if let Some(parent) = dir.parent() {
            self.sync_dir(parent).await?;
        }
        Ok(())
    }

    /// Removes the bytes a `.deleting` marker names, then the marker, then makes it durable.
    async fn finish_delete(
        &self,
        dir: &Path,
        marker: &Path,
        pending: &ObjectRecord,
    ) -> StoreResult<()> {
        let h = object_hash(&pending.key);
        self.remove_bytes(&dir.join(format!("{h}.{}.bin", pending.generation)))
            .await?;
        match fs::remove_file(marker).await {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_err(&e)),
        }
        self.sync_dir(dir).await
    }

    /// Removes object bytes (a missing file is already gone).
    async fn remove_bytes(&self, path: &Path) -> StoreResult<()> {
        if self.faults.fail_remove.load(Ordering::SeqCst) {
            return Err(StoreError::Unavailable(
                "injected removal failure".to_owned(),
            ));
        }
        match fs::remove_file(path).await {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(io_err(&e)),
        }
    }

    /// Opens (creating it when missing) the store at `config.dir`, with the signing key from
    /// the configuration or the one persisted in the directory. `app_origin` is the CORS origin
    /// of the app (`http.app_origin`).
    ///
    /// # Errors
    /// The directory cannot be created or canonicalised, or the key cannot be read or created.
    pub fn open(config: &LocalConfig, app_origin: &str) -> StoreResult<Self> {
        std::fs::create_dir_all(&config.dir).map_err(|e| io_err(&e))?;
        let root = std::fs::canonicalize(&config.dir).map_err(|e| io_err(&e))?;
        let key = match &config.signing_key {
            Some(secret) => secret.expose().as_bytes().to_vec(),
            None => load_or_create_key(&root).map_err(|e| io_err(&e))?,
        };
        Ok(Self {
            faults: Arc::default(),
            root,
            signer: Signer::new(&key),
            blob_origin: config.blob_origin.trim_end_matches('/').to_owned(),
            beside: format!("http://{}", on_this_machine(config.blob_listen)),
            app_origin: app_origin.to_owned(),
            single_cap: AtomicU64::new(wrapt_files_api::SINGLE_UPLOAD_LIMIT_BYTES),
            part_cap: AtomicU64::new(
                wrapt_files_api::PART_SIZE_BYTES.max(wrapt_files_api::LARGE_PART_SIZE_BYTES),
            ),
        })
    }

    /// Sets the byte caps the blob listener enforces while streaming a body: `single` for one
    /// `PUT`, `part` for one multipart part. They default to ADR-0014's single-upload limit and
    /// its largest part size; the app sets them from `[files.limits]`.
    pub fn set_upload_caps(&self, single: u64, part: u64) {
        self.single_cap.store(single, Ordering::Relaxed);
        self.part_cap.store(part, Ordering::Relaxed);
    }

    /// The `(single, part)` byte caps of [`Self::set_upload_caps`].
    #[must_use]
    pub fn upload_caps(&self) -> (u64, u64) {
        (
            self.single_cap.load(Ordering::Relaxed),
            self.part_cap.load(Ordering::Relaxed),
        )
    }

    /// The test seam (see [`StoreFaults`]).
    #[must_use]
    pub fn faults(&self) -> Arc<StoreFaults> {
        Arc::clone(&self.faults)
    }

    /// The canonical root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The app origin CORS answers for.
    #[must_use]
    pub fn app_origin(&self) -> &str {
        &self.app_origin
    }

    /// The origin signed URLs name.
    #[must_use]
    pub fn blob_origin(&self) -> &str {
        &self.blob_origin
    }

    // ---- paths ----

    fn bucket_dir(&self, bucket: &str) -> StoreResult<PathBuf> {
        validate_bucket(bucket)?;
        Ok(self.root.join(bucket))
    }

    /// `(h2 directory, record path, hash)` of a key; validates bucket and key.
    fn object_paths(&self, bucket: &str, key: &str) -> StoreResult<(PathBuf, PathBuf, String)> {
        validate_key(key)?;
        let h = object_hash(key);
        let dir = self.bucket_dir(bucket)?.join("objects").join(&h[..2]);
        let record = dir.join(format!("{h}.json"));
        Ok((dir, record, h))
    }

    async fn guard_chain(&self, bucket: &str, h2_dir: Option<&Path>) -> StoreResult<()> {
        let bdir = self.bucket_dir(bucket)?;
        refuse_symlink(&bdir).await?;
        refuse_symlink(&bdir.join("objects")).await?;
        if let Some(d) = h2_dir {
            refuse_symlink(d).await?;
        }
        Ok(())
    }

    async fn ensure_dirs(&self, bucket: &str) -> StoreResult<PathBuf> {
        let bdir = self.bucket_dir(bucket)?;
        self.ensure_dir(&bdir).await?;
        for sub in ["objects", "uploads", "tmp"] {
            self.ensure_dir(&bdir.join(sub)).await?;
        }
        Ok(bdir)
    }

    async fn read_record(&self, bucket: &str, key: &str) -> StoreResult<Option<ObjectRecord>> {
        let (dir, record, _) = self.object_paths(bucket, key)?;
        self.guard_chain(bucket, Some(&dir)).await?;
        refuse_symlink(&record).await?;
        let bytes = match fs::read(&record).await {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_err(&e)),
        };
        let rec: ObjectRecord = serde_json::from_slice(&bytes)
            .map_err(|_| StoreError::Other("corrupt object record".to_owned()))?;
        if rec.key != key {
            return Err(StoreError::Other("corrupt object record".to_owned()));
        }
        Ok(Some(rec))
    }

    fn bin_path(dir: &Path, key: &str, generation: &str) -> PathBuf {
        dir.join(format!("{}.{generation}.bin", object_hash(key)))
    }

    // ---- writing ----

    /// Streams `body` into a fresh file in `<bucket>/tmp/`, fsynced; returns its path, size and
    /// SHA-256.
    async fn write_tmp(
        &self,
        bucket: &str,
        mut body: ByteStream,
    ) -> StoreResult<(PathBuf, u64, [u8; 32])> {
        let bdir = self.ensure_dirs(bucket).await?;
        let path = bdir
            .join("tmp")
            .join(uuid::Uuid::new_v4().simple().to_string());
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await
            .map_err(|e| io_err(&e))?;
        let mut hasher = Sha256::new();
        let mut size = 0u64;
        let res: StoreResult<()> = async {
            while let Some(chunk) = body.next().await {
                let chunk = chunk?;
                hasher.update(&chunk);
                size += chunk.len() as u64;
                f.write_all(&chunk).await.map_err(|e| io_err(&e))?;
            }
            f.flush().await.map_err(|e| io_err(&e))?;
            f.sync_all().await.map_err(|e| io_err(&e))
        }
        .await;
        if let Err(e) = res {
            let _ = fs::remove_file(&path).await;
            return Err(e);
        }
        Ok((path, size, hasher.finalize().into()))
    }

    /// Publishes the fsynced file `tmp_bin` as the bytes of `key` (plan D3): bytes under a fresh
    /// generation, then the record renamed into place (the commit), then the old generation goes.
    #[allow(clippy::too_many_arguments)]
    async fn commit(
        &self,
        bucket: &str,
        key: &str,
        tmp_bin: &Path,
        size: u64,
        etag: String,
        content_type: &str,
        cache_control: Option<&str>,
    ) -> StoreResult<ObjectHead> {
        let res = self
            .commit_inner(
                bucket,
                key,
                tmp_bin,
                size,
                &etag,
                content_type,
                cache_control,
            )
            .await;
        if res.is_err() {
            let _ = fs::remove_file(tmp_bin).await;
        }
        res.map(|()| ObjectHead {
            size,
            etag,
            content_type: Some(content_type.to_owned()),
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn commit_inner(
        &self,
        bucket: &str,
        key: &str,
        tmp_bin: &Path,
        size: u64,
        etag: &str,
        content_type: &str,
        cache_control: Option<&str>,
    ) -> StoreResult<()> {
        let bdir = self.ensure_dirs(bucket).await?;
        let (dir, record_path, h) = self.object_paths(bucket, key)?;
        self.ensure_dir(&dir).await?;
        self.guard_chain(bucket, Some(&dir)).await?;
        refuse_symlink(&record_path).await?;
        let previous = self.read_record(bucket, key).await?;

        let generation = uuid::Uuid::new_v4().simple().to_string();
        let bin = dir.join(format!("{h}.{generation}.bin"));
        fs::rename(tmp_bin, &bin).await.map_err(|e| io_err(&e))?;

        let record = ObjectRecord {
            key: key.to_owned(),
            generation,
            size,
            etag: etag.to_owned(),
            content_type: content_type.to_owned(),
            cache_control: cache_control.map(ToOwned::to_owned),
        };
        let json = serde_json::to_vec(&record)
            .map_err(|_| StoreError::Other("cannot encode the object record".to_owned()))?;
        let tmp_record = bdir
            .join("tmp")
            .join(format!("{}.json", uuid::Uuid::new_v4().simple()));
        let published = async {
            write_file_durably(&tmp_record, &json).await?;
            fs::rename(&tmp_record, &record_path)
                .await
                .map_err(|e| io_err(&e))
        }
        .await;
        if let Err(e) = published {
            let _ = fs::remove_file(&tmp_record).await;
            let _ = fs::remove_file(&bin).await;
            return Err(e);
        }
        self.sync_dir(&dir).await?;
        if let Some(prev) = previous {
            let _ = fs::remove_file(Self::bin_path(&dir, key, &prev.generation)).await;
        }
        Ok(())
    }

    async fn put_bytes(
        &self,
        bucket: &str,
        key: &str,
        content_type: &str,
        cache_control: Option<&str>,
        bytes: Vec<u8>,
    ) -> StoreResult<ObjectHead> {
        let body = futures_util::stream::once(async move { Ok(Bytes::from(bytes)) }).boxed();
        self.put_stream(bucket, key, content_type, cache_control, body)
            .await
    }

    /// Writes an object from a stream, as a single PUT. For the blob server.
    ///
    /// # Errors
    /// An invalid bucket or key, a failing stream or a disk error.
    pub async fn put_stream(
        &self,
        bucket: &str,
        key: &str,
        content_type: &str,
        cache_control: Option<&str>,
        body: ByteStream,
    ) -> StoreResult<ObjectHead> {
        validate_bucket(bucket)?;
        validate_key(key)?;
        let (tmp, size, digest) = self.write_tmp(bucket, body).await?;
        self.commit(
            bucket,
            key,
            &tmp,
            size,
            quoted_etag(&digest),
            content_type,
            cache_control,
        )
        .await
    }

    // ---- multipart ----

    async fn upload_dir(&self, bucket: &str, key: &str, upload_id: &str) -> StoreResult<PathBuf> {
        let bdir = self.bucket_dir(bucket)?;
        validate_key(key)?;
        let id_ok = upload_id.len() == 32
            && upload_id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if !id_ok {
            return Err(StoreError::NoSuchUpload);
        }
        refuse_symlink(&bdir).await?;
        refuse_symlink(&bdir.join("uploads")).await?;
        let dir = bdir.join("uploads").join(upload_id);
        refuse_symlink(&dir).await?;
        match fs::read_to_string(dir.join("key")).await {
            Ok(k) if k == key => Ok(dir),
            Ok(_) => Err(StoreError::NoSuchUpload),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Err(StoreError::NoSuchUpload),
            Err(e) => Err(io_err(&e)),
        }
    }

    /// Writes one part of a multipart upload from a stream and returns its quoted ETag. For the
    /// blob server.
    ///
    /// # Errors
    /// `NoSuchUpload` for an unknown id; an invalid part number, bucket or key; a disk error.
    pub async fn put_part_stream(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        n: u32,
        body: ByteStream,
    ) -> StoreResult<String> {
        if !(1..=MAX_PARTS).contains(&n) {
            return Err(StoreError::Other("invalid part number".to_owned()));
        }
        let dir = self.upload_dir(bucket, key, upload_id).await?;
        let (tmp, size, digest) = self.write_tmp(bucket, body).await?;
        let etag = quoted_etag(&digest);
        let bdir = self.bucket_dir(bucket)?;
        let generation = uuid::Uuid::new_v4().simple().to_string();
        let part_file = dir.join(format!("{n}.{generation}.part"));
        let record_path = dir.join(format!("{n}.json"));
        let tmp_record = bdir
            .join("tmp")
            .join(format!("{}.json", uuid::Uuid::new_v4().simple()));
        let res: StoreResult<Option<PartRecord>> = async {
            let previous = read_part_record(&record_path).await;
            // The bytes under their own generation name first, then the record naming it,
            // renamed last: a part exists, with its ETag, once the record is in place.
            fs::rename(&tmp, &part_file)
                .await
                .map_err(|e| no_such_upload(&e))?;
            let json = serde_json::to_vec(&PartRecord {
                generation: generation.clone(),
                etag: etag.clone(),
                size,
            })
            .map_err(|_| StoreError::Other("cannot encode the part record".to_owned()))?;
            write_file_durably(&tmp_record, &json).await?;
            fs::rename(&tmp_record, &record_path)
                .await
                .map_err(|e| no_such_upload(&e))?;
            Ok(previous)
        }
        .await;
        match res {
            Ok(previous) => {
                if let Some(prev) = previous {
                    let _ =
                        fs::remove_file(dir.join(format!("{n}.{}.part", prev.generation))).await;
                }
                Ok(etag)
            }
            Err(e) => {
                let _ = fs::remove_file(&tmp).await;
                let _ = fs::remove_file(&tmp_record).await;
                let _ = fs::remove_file(&part_file).await;
                Err(e)
            }
        }
    }

    /// The committed part records of an upload, by part number.
    async fn part_records(&self, dir: &Path) -> StoreResult<Vec<(u32, PartRecord)>> {
        let mut rd = fs::read_dir(dir).await.map_err(|e| no_such_upload(&e))?;
        let mut parts = Vec::new();
        while let Some(entry) = rd.next_entry().await.map_err(|e| io_err(&e))? {
            let name = entry.file_name();
            let Some(n) = name
                .to_str()
                .and_then(|s| s.strip_suffix(".json"))
                .and_then(|s| s.parse::<u32>().ok())
            else {
                continue;
            };
            if !entry.file_type().await.is_ok_and(|t| t.is_file()) {
                continue;
            }
            if let Some(rec) = read_part_record(&entry.path()).await {
                parts.push((n, rec));
            }
        }
        parts.sort_by_key(|(n, _)| *n);
        Ok(parts)
    }

    async fn stored_parts(&self, dir: &Path) -> StoreResult<Vec<StoredPart>> {
        Ok(self
            .part_records(dir)
            .await?
            .into_iter()
            .map(|(n, r)| StoredPart {
                n,
                etag: r.etag,
                size: r.size,
            })
            .collect())
    }

    // ---- reading ----

    /// Opens an object once and pins that generation: the record and an open file handle, so a
    /// concurrent overwrite or delete cannot change what is read. For the blob server.
    ///
    /// # Errors
    /// `NotFound` when the object has no record or no bytes; an invalid bucket or key.
    pub async fn open_pinned(&self, bucket: &str, key: &str) -> StoreResult<PinnedObject> {
        for _ in 0..3 {
            let Some(record) = self.read_record(bucket, key).await? else {
                return Err(StoreError::NotFound);
            };
            let (dir, _, _) = self.object_paths(bucket, key)?;
            let bin = Self::bin_path(&dir, key, &record.generation);
            refuse_symlink(&bin).await?;
            match fs::File::open(&bin).await {
                Ok(file) => return Ok(PinnedObject { record, file }),
                // An overwrite removed this generation between the two reads: read again.
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(io_err(&e)),
            }
        }
        Err(StoreError::NotFound)
    }

    /// Opens an object, or `range` of it (clamped), for reading. For the blob server.
    ///
    /// # Errors
    /// `NotFound` when the object has no record or no bytes; an invalid bucket or key.
    pub async fn open_for_get(
        &self,
        bucket: &str,
        key: &str,
        range: Option<Range<u64>>,
    ) -> StoreResult<OpenedObject> {
        self.open_pinned(bucket, key)
            .await?
            .into_opened(range)
            .await
    }

    // ---- signed URLs ----

    #[allow(clippy::too_many_arguments)]
    fn signed_url(
        &self,
        op: BlobOp,
        bucket: &str,
        key: &str,
        ttl: Duration,
        start: Timestamp,
        ct: Option<&str>,
        cd: Option<&str>,
        upload_id: Option<&str>,
        part: Option<u32>,
    ) -> StoreResult<String> {
        validate_bucket(bucket)?;
        validate_key(key)?;
        let exp =
            unix_seconds(start).saturating_add(i64::try_from(ttl.as_secs()).unwrap_or(i64::MAX));
        let sig = self.signer.sign(
            &BlobClaims {
                op: op.as_str(),
                bucket,
                key,
                ct,
                cd,
                upload_id,
                part,
            },
            exp,
        );
        let mut url = format!(
            "{}/b/{bucket}/{}?op={}&exp={exp}",
            self.blob_origin,
            pct(key, true),
            op.as_str()
        );
        if let Some(ct) = ct {
            url.push_str("&ct=");
            url.push_str(&pct(ct, false));
        }
        if let Some(cd) = cd {
            url.push_str("&cd=");
            url.push_str(&pct(cd, false));
        }
        if let Some(id) = upload_id {
            url.push_str("&uploadId=");
            url.push_str(&pct(id, false));
        }
        if let Some(n) = part {
            url.push_str(&format!("&partNumber={n}"));
        }
        url.push_str("&sig=");
        url.push_str(&sig);
        Ok(url)
    }

    /// Whether the signature of a request to `bucket/key` (decoded, validated) holds and has not
    /// expired at `now` (Unix seconds). For the blob server.
    #[must_use]
    pub fn verify_signed(
        &self,
        op: BlobOp,
        bucket: &str,
        key: &str,
        q: &SignedQuery<'_>,
        now: i64,
    ) -> bool {
        let claims = BlobClaims {
            op: op.as_str(),
            bucket,
            key,
            ct: q.ct,
            cd: q.cd,
            upload_id: q.upload_id,
            part: q.part,
        };
        self.signer.verify(&claims, q.exp, q.sig, now)
    }

    /// Parses and verifies a whole blob URL as [`presign_get`](ObjectStore::presign_get) and
    /// its siblings issue it, at `now` (Unix seconds): the path is decoded once, the bucket and
    /// key validated, the signature and expiry checked.
    ///
    /// # Errors
    /// [`BlobDenied`].
    pub fn verify_url(&self, url: &str, now: i64) -> Result<VerifiedBlob, BlobDenied> {
        let rest = url
            .strip_prefix(self.blob_origin.as_str())
            .and_then(|r| r.strip_prefix("/b/"))
            .ok_or(BlobDenied::Malformed)?;
        let (path, query) = rest.split_once('?').ok_or(BlobDenied::Malformed)?;
        let (bucket, key) = path.split_once('/').ok_or(BlobDenied::Malformed)?;
        let bucket = pct_decode(bucket).ok_or(BlobDenied::Malformed)?;
        let key = pct_decode(key).ok_or(BlobDenied::Malformed)?;
        let (mut op, mut exp, mut ct, mut cd, mut upload_id, mut part, mut sig) =
            (None, None, None, None, None, None, None);
        for pair in query.split('&') {
            let (k, v) = pair.split_once('=').ok_or(BlobDenied::Malformed)?;
            let v = pct_decode(v).ok_or(BlobDenied::Malformed)?;
            match k {
                "op" => op = BlobOp::parse(&v),
                "exp" => exp = v.parse::<i64>().ok(),
                "ct" => ct = Some(v),
                "cd" => cd = Some(v),
                "uploadId" => upload_id = Some(v),
                "partNumber" => part = v.parse::<u32>().ok(),
                "sig" => sig = Some(v),
                _ => return Err(BlobDenied::Malformed),
            }
        }
        let (Some(op), Some(exp), Some(sig)) = (op, exp, sig) else {
            return Err(BlobDenied::Malformed);
        };
        validate_bucket(&bucket).map_err(|_| BlobDenied::InvalidKey)?;
        validate_key(&key).map_err(|_| BlobDenied::InvalidKey)?;
        let q = SignedQuery {
            exp,
            ct: ct.as_deref(),
            cd: cd.as_deref(),
            upload_id: upload_id.as_deref(),
            part,
            sig: &sig,
        };
        if !self.verify_signed(op, &bucket, &key, &q, now) {
            return Err(BlobDenied::Forbidden);
        }
        Ok(VerifiedBlob {
            op,
            bucket,
            key,
            ct,
            cd,
            upload_id,
            part,
        })
    }

    /// [`verify_url`](Self::verify_url) at the service clock.
    ///
    /// # Errors
    /// [`BlobDenied`].
    pub fn verify_url_now(&self, url: &str) -> Result<VerifiedBlob, BlobDenied> {
        self.verify_url(url, now_seconds())
    }

    // ---- buckets ----

    async fn write_bucket_meta(&self, bucket: &str, meta: &BucketMeta) -> StoreResult<()> {
        let bdir = self.ensure_dirs(bucket).await?;
        let json = serde_json::to_vec(meta)
            .map_err(|_| StoreError::Other("cannot encode the bucket setup".to_owned()))?;
        let tmp = bdir
            .join("tmp")
            .join(format!("{}.json", uuid::Uuid::new_v4().simple()));
        write_file_durably(&tmp, &json).await?;
        if let Err(e) = fs::rename(&tmp, bdir.join("bucket.json")).await {
            let _ = fs::remove_file(&tmp).await;
            return Err(io_err(&e));
        }
        self.sync_dir(&bdir).await
    }

    /// The recorded setup of a bucket; `None` when it has none.
    ///
    /// # Errors
    /// An invalid bucket or an unreadable file.
    pub async fn bucket_meta(&self, bucket: &str) -> StoreResult<Option<BucketMeta>> {
        let bdir = self.bucket_dir(bucket)?;
        match fs::read(bdir.join("bucket.json")).await {
            Ok(b) => serde_json::from_slice(&b)
                .map(Some)
                .map_err(|_| StoreError::Other("corrupt bucket setup".to_owned())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(io_err(&e)),
        }
    }
}

async fn read_part_record(path: &Path) -> Option<PartRecord> {
    serde_json::from_slice(&fs::read(path).await.ok()?).ok()
}

#[async_trait]
impl ObjectStore for LocalDiskStore {
    async fn put_object(
        &self,
        bucket: &str,
        key: &str,
        content_type: &str,
        bytes: Vec<u8>,
    ) -> StoreResult<()> {
        self.put_bytes(bucket, key, content_type, None, bytes)
            .await
            .map(|_| ())
    }

    async fn put_object_with_cache_control(
        &self,
        bucket: &str,
        key: &str,
        content_type: &str,
        cache_control: &str,
        bytes: Vec<u8>,
    ) -> StoreResult<()> {
        self.put_bytes(bucket, key, content_type, Some(cache_control), bytes)
            .await
            .map(|_| ())
    }

    async fn presign_put(
        &self,
        bucket: &str,
        key: &str,
        ttl: Duration,
        start: Timestamp,
    ) -> StoreResult<String> {
        self.signed_url(BlobOp::Put, bucket, key, ttl, start, None, None, None, None)
    }

    async fn presign_put_beside(
        &self,
        bucket: &str,
        key: &str,
        ttl: Duration,
        start: Timestamp,
    ) -> StoreResult<String> {
        // The signature is over the path and the query, not over the host.
        let url = self.presign_put(bucket, key, ttl, start).await?;
        let path = url.strip_prefix(&self.blob_origin).unwrap_or(&url);
        Ok(format!("{}{path}", self.beside))
    }

    async fn create_multipart(&self, bucket: &str, key: &str) -> StoreResult<String> {
        self.create_multipart_typed(bucket, key, DEFAULT_CONTENT_TYPE)
            .await
    }

    async fn create_multipart_typed(
        &self,
        bucket: &str,
        key: &str,
        content_type: &str,
    ) -> StoreResult<String> {
        validate_key(key)?;
        let bdir = self.ensure_dirs(bucket).await?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let dir = bdir.join("uploads").join(&id);
        fs::create_dir(&dir).await.map_err(|e| io_err(&e))?;
        if let Err(e) = fs::write(dir.join("key"), key.as_bytes()).await {
            let _ = fs::remove_dir_all(&dir).await;
            return Err(io_err(&e));
        }
        if content_type != DEFAULT_CONTENT_TYPE
            && let Err(e) = fs::write(dir.join("content-type"), content_type.as_bytes()).await
        {
            let _ = fs::remove_dir_all(&dir).await;
            return Err(io_err(&e));
        }
        if let Err(e) = self.sync_dir(&dir).await {
            let _ = fs::remove_dir_all(&dir).await;
            return Err(e);
        }
        self.sync_dir(&bdir.join("uploads")).await?;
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
        let body = futures_util::stream::once(async move { Ok(bytes) }).boxed();
        self.put_part_stream(bucket, key, upload_id, n, body).await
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
        if !(1..=MAX_PARTS).contains(&n) {
            return Err(StoreError::Other("invalid part number".to_owned()));
        }
        self.signed_url(
            BlobOp::Part,
            bucket,
            key,
            ttl,
            start,
            None,
            None,
            Some(upload_id),
            Some(n),
        )
    }

    async fn list_parts(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
    ) -> StoreResult<Vec<StoredPart>> {
        let dir = self.upload_dir(bucket, key, upload_id).await?;
        self.stored_parts(&dir).await
    }

    async fn complete_multipart(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        parts: &[CompletedPart],
    ) -> StoreResult<()> {
        let dir = self.upload_dir(bucket, key, upload_id).await?;
        let invalid = || StoreError::Other("invalid part list".to_owned());
        if parts.is_empty() || parts.windows(2).any(|w| w[0].n >= w[1].n) {
            return Err(invalid());
        }
        // Read the part records once and open the validated generations by name; the handles
        // are held throughout, so a concurrent re-upload cannot change what is assembled.
        let stored = self.part_records(&dir).await?;
        let mut ordered: Vec<(String, fs::File)> = Vec::with_capacity(parts.len());
        for want in parts {
            let (_, have) = stored
                .iter()
                .find(|(n, _)| *n == want.n)
                .ok_or_else(invalid)?;
            if !same_etag(&have.etag, &want.etag) {
                return Err(invalid());
            }
            let file = fs::File::open(dir.join(format!("{}.{}.part", want.n, have.generation)))
                .await
                .map_err(|e| match io_err(&e) {
                    StoreError::NotFound => invalid(),
                    other => other,
                })?;
            ordered.push((have.etag.clone(), file));
        }

        let bdir = self.ensure_dirs(bucket).await?;
        let tmp = bdir
            .join("tmp")
            .join(uuid::Uuid::new_v4().simple().to_string());
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .await
            .map_err(|e| io_err(&e))?;
        let assembled: StoreResult<u64> = async {
            let mut size = 0u64;
            for (_, part) in &mut ordered {
                size += tokio::io::copy(part, &mut out)
                    .await
                    .map_err(|e| io_err(&e))?;
            }
            out.flush().await.map_err(|e| io_err(&e))?;
            out.sync_all().await.map_err(|e| io_err(&e))?;
            Ok(size)
        }
        .await;
        drop(out);
        let size = match assembled {
            Ok(s) => s,
            Err(e) => {
                let _ = fs::remove_file(&tmp).await;
                return Err(e);
            }
        };
        let mut hasher = Sha256::new();
        for (etag, _) in &ordered {
            hasher.update(etag.as_bytes());
        }
        let etag = format!("\"{}-{}\"", &hex(&hasher.finalize())[..32], ordered.len());
        let content_type = fs::read_to_string(dir.join("content-type"))
            .await
            .ok()
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| DEFAULT_CONTENT_TYPE.to_owned());
        self.commit(bucket, key, &tmp, size, etag, &content_type, None)
            .await?;
        let _ = fs::remove_dir_all(&dir).await;
        Ok(())
    }

    async fn abort_multipart(&self, bucket: &str, key: &str, upload_id: &str) -> StoreResult<()> {
        match self.upload_dir(bucket, key, upload_id).await {
            Ok(dir) => {
                let _ = fs::remove_dir_all(&dir).await;
                Ok(())
            }
            Err(StoreError::NoSuchUpload) => Ok(()),
            Err(e) => Err(e),
        }
    }

    async fn head(&self, bucket: &str, key: &str) -> StoreResult<Option<ObjectHead>> {
        let Some(record) = self.read_record(bucket, key).await? else {
            return Ok(None);
        };
        let (dir, _, _) = self.object_paths(bucket, key)?;
        let bin = Self::bin_path(&dir, key, &record.generation);
        match fs::symlink_metadata(&bin).await {
            Ok(m) if m.file_type().is_symlink() => Err(symlink_refused()),
            Ok(_) => Ok(Some(ObjectHead {
                size: record.size,
                etag: record.etag,
                content_type: Some(record.content_type),
            })),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(io_err(&e)),
        }
    }

    async fn copy(
        &self,
        bucket: &str,
        from: &str,
        to: &str,
        if_match_etag: &str,
    ) -> StoreResult<()> {
        validate_key(to)?;
        let src = self.open_for_get(bucket, from, None).await?;
        if !same_etag(&src.record.etag, if_match_etag) {
            return Err(StoreError::PreconditionFailed);
        }
        let (tmp, size, _) = self.write_tmp(bucket, src.stream.body).await?;
        self.commit(
            bucket,
            to,
            &tmp,
            size,
            src.record.etag.clone(),
            &src.record.content_type,
            src.record.cache_control.as_deref(),
        )
        .await
        .map(|_| ())
    }

    async fn read_range(&self, bucket: &str, key: &str, range: Range<u64>) -> StoreResult<Vec<u8>> {
        let mut opened = self.open_for_get(bucket, key, Some(range)).await?;
        let mut out = Vec::new();
        while let Some(chunk) = opened.stream.body.next().await {
            out.extend_from_slice(&chunk?);
        }
        Ok(out)
    }

    async fn sha256(&self, bucket: &str, key: &str) -> StoreResult<[u8; 32]> {
        let mut opened = self.open_for_get(bucket, key, None).await?;
        let mut hasher = Sha256::new();
        while let Some(chunk) = opened.stream.body.next().await {
            hasher.update(&chunk?);
        }
        Ok(hasher.finalize().into())
    }

    async fn get_stream(
        &self,
        bucket: &str,
        key: &str,
        range: Option<Range<u64>>,
    ) -> StoreResult<ObjectStream> {
        Ok(self.open_for_get(bucket, key, range).await?.stream)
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
        self.signed_url(
            BlobOp::Get,
            bucket,
            key,
            ttl,
            start,
            Some(response_content_type),
            Some(response_content_disposition),
            None,
            None,
        )
    }

    async fn delete_all_versions(&self, bucket: &str, key: &str) -> StoreResult<u64> {
        let (dir, record_path, h) = self.object_paths(bucket, key)?;
        let marker = dir.join(format!("{h}.deleting"));
        let mut count = 0;
        // A removal an earlier call left pending is finished first.
        if let Some(pending) = read_marker(&marker).await? {
            self.finish_delete(&dir, &marker, &pending).await?;
            count = 1;
        }
        if self.read_record(bucket, key).await?.is_none() {
            return Ok(count);
        }
        // The record becomes the marker (same bytes): the object is absent to readers at once
        // and the marker keeps the generation to remove, whatever happens next.
        match fs::rename(&record_path, &marker).await {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(count),
            Err(e) => return Err(io_err(&e)),
        }
        if let Some(pending) = read_marker(&marker).await? {
            self.finish_delete(&dir, &marker, &pending).await?;
        }
        Ok(1)
    }

    async fn list_keys(&self, bucket: &str, prefix: &str) -> StoreResult<Vec<String>> {
        Ok(self
            .list_entries(bucket, prefix)
            .await?
            .into_iter()
            .map(|(key, _)| key)
            .collect())
    }

    async fn list_objects(&self, bucket: &str, prefix: &str) -> StoreResult<Vec<ObjectEntry>> {
        Ok(self
            .list_entries(bucket, prefix)
            .await?
            .into_iter()
            .map(|(key, size)| ObjectEntry { key, size })
            .collect())
    }

    async fn ensure_bucket(&self, bucket: &str, setup: &BucketSetup) -> StoreResult<()> {
        self.write_bucket_meta(
            bucket,
            &BucketMeta {
                cors_origin: Some(setup.cors_origin.clone()),
                abort_incomplete_after_days: Some(setup.abort_incomplete_after_days),
                staging_expire_after_days: Some(setup.staging_expire_after_days),
                expire_after_days: None,
            },
        )
        .await
    }

    async fn ensure_expiring_bucket(
        &self,
        bucket: &str,
        expire_after_days: u32,
    ) -> StoreResult<()> {
        expiry_days(expire_after_days)?;
        self.write_bucket_meta(
            bucket,
            &BucketMeta {
                expire_after_days: Some(expire_after_days),
                ..BucketMeta::default()
            },
        )
        .await
    }
}
