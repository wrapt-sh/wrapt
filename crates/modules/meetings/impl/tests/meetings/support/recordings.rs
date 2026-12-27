//! Fakes for native recordings: Meet and Drive, Zoom, Files (ingest and purge) and Privacy.
//! All media bytes are generated: an `ftyp isom` header and deterministic filler.
#![allow(dead_code, clippy::unwrap_used)]

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use bytes::Bytes;
use futures_core::future::BoxFuture;
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_files_api::{
    FileMeta, FileStatus, FilesError, FilesService, IngestBody, IngestDraft, MediaGrant,
    MediaPackageDraft, MediaProbe, PackagedMedia, PurgeOutcome, Purpose,
};
use wrapt_integrations_api::{
    ByteStream, ConnectionId, DriveFileMeta, DriveFileRead, GoogleMeetRecordings,
    IntegrationsError, ZoomRecordingFile, ZoomRecordingMeta, ZoomRecordingRead, ZoomRecordings,
};
use wrapt_privacy_api::{Consent, ConsentDraft, IdentifierKind, PrivacyError, PrivacyService};

/// A minimal MP4: an `ftyp isom` box followed by `len - 24` bytes of deterministic filler.
pub fn mp4(len: usize) -> Vec<u8> {
    let mut out = vec![
        0x00, 0x00, 0x00, 0x18, 0x66, 0x74, 0x79, 0x70, 0x69, 0x73, 0x6f, 0x6d, 0x00, 0x00, 0x02,
        0x00, 0x69, 0x73, 0x6f, 0x6d, 0x69, 0x73, 0x6f, 0x32,
    ];
    let mut i = 0usize;
    while out.len() < len {
        out.push(u8::try_from(i % 251).unwrap());
        i += 1;
    }
    out.truncate(len.max(24));
    out
}

fn chunks(data: &[u8]) -> ByteStream {
    let parts: Vec<std::io::Result<Bytes>> = data
        .chunks(16 * 1024)
        .map(|c| Ok(Bytes::copy_from_slice(c)))
        .collect();
    futures_util::stream::iter(parts).boxed()
}

pub fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

// ---- Meet and Drive ---------------------------------------------------------------------

#[derive(Clone)]
pub enum DriveAnswer {
    Found {
        size: Option<u64>,
        duration_ms: Option<u64>,
        trashed: bool,
        bytes: Vec<u8>,
    },
    NotFound,
    Forbidden,
    Error,
    /// The metadata reads fine, the download is refused with a 403.
    DownloadForbidden {
        size: u64,
    },
    /// The metadata reads fine, the download is refused with a 404.
    DownloadMissing {
        size: u64,
    },
}

#[derive(Default)]
pub struct FakeMeetRecordings {
    files: Mutex<HashMap<(Uuid, String), DriveAnswer>>,
    pub reads: Mutex<Vec<(Uuid, String)>>,
    pub downloads: Mutex<Vec<(Uuid, String)>>,
}

impl FakeMeetRecordings {
    pub fn put(&self, connection: Uuid, file: &str, len: usize, duration_ms: Option<u64>) {
        self.set(
            connection,
            file,
            DriveAnswer::Found {
                size: Some(len as u64),
                duration_ms,
                trashed: false,
                bytes: mp4(len),
            },
        );
    }
    pub fn set(&self, connection: Uuid, file: &str, answer: DriveAnswer) {
        self.files
            .lock()
            .unwrap()
            .insert((connection, file.to_owned()), answer);
    }
    pub fn download_count(&self) -> usize {
        self.downloads.lock().unwrap().len()
    }
}

#[async_trait]
impl GoogleMeetRecordings for FakeMeetRecordings {
    async fn drive_file(
        &self,
        _cx: &Ctx,
        connection_id: ConnectionId,
        file_id: &str,
    ) -> Result<DriveFileRead, IntegrationsError> {
        let key = (connection_id.as_uuid(), file_id.to_owned());
        self.reads.lock().unwrap().push(key.clone());
        match self.files.lock().unwrap().get(&key).cloned() {
            Some(DriveAnswer::Found {
                size,
                duration_ms,
                trashed,
                ..
            }) => Ok(DriveFileRead::Found(DriveFileMeta {
                size,
                mime_type: "video/mp4".to_owned(),
                md5: None,
                duration_ms,
                trashed,
            })),
            Some(
                DriveAnswer::DownloadForbidden { size } | DriveAnswer::DownloadMissing { size },
            ) => Ok(DriveFileRead::Found(DriveFileMeta {
                size: Some(size),
                mime_type: "video/mp4".to_owned(),
                md5: None,
                duration_ms: None,
                trashed: false,
            })),
            Some(DriveAnswer::Forbidden) => Ok(DriveFileRead::Forbidden),
            Some(DriveAnswer::Error) => Err(IntegrationsError::ProviderUnavailable),
            Some(DriveAnswer::NotFound) | None => Ok(DriveFileRead::NotFound),
        }
    }

    async fn download(
        &self,
        _cx: &Ctx,
        connection_id: ConnectionId,
        file_id: &str,
    ) -> Result<ByteStream, IntegrationsError> {
        let key = (connection_id.as_uuid(), file_id.to_owned());
        self.downloads.lock().unwrap().push(key.clone());
        match self.files.lock().unwrap().get(&key).cloned() {
            Some(DriveAnswer::Found { bytes, .. }) => Ok(chunks(&bytes)),
            Some(DriveAnswer::DownloadForbidden { .. }) => Err(IntegrationsError::Forbidden),
            _ => Err(IntegrationsError::NotFound),
        }
    }
}

// ---- Zoom -------------------------------------------------------------------------------

#[derive(Default)]
pub struct FakeZoom {
    recordings: Mutex<HashMap<String, ZoomRecordingMeta>>,
    bodies: Mutex<HashMap<(String, String), Vec<u8>>>,
    pub reads: Mutex<Vec<String>>,
    pub downloads: Mutex<Vec<(String, String)>>,
    /// The answer of `meeting_in_account`; `None` stands for "cannot tell".
    pub host: Mutex<Option<Result<Option<bool>, IntegrationsError>>>,
    /// The meeting ids `meeting_in_account` was asked about.
    pub host_checks: Mutex<Vec<i64>>,
}

pub fn zoom_file(
    id: &str,
    recording_type: &str,
    file_type: &str,
    size: u64,
    start: &str,
    end: &str,
    status: &str,
) -> ZoomRecordingFile {
    ZoomRecordingFile {
        id: id.to_owned(),
        recording_type: Some(recording_type.to_owned()),
        file_type: file_type.to_owned(),
        file_extension: Some(file_type.to_owned()),
        file_size: size,
        status: status.to_owned(),
        recording_start: Some(ts(start)),
        recording_end: Some(ts(end)),
    }
}

impl FakeZoom {
    pub fn put(&self, uuid: &str, meeting_id: i64, start: &str, files: Vec<ZoomRecordingFile>) {
        let mut bodies = self.bodies.lock().unwrap();
        for f in &files {
            bodies.insert(
                (uuid.to_owned(), f.id.clone()),
                mp4(usize::try_from(f.file_size).unwrap()),
            );
        }
        self.recordings.lock().unwrap().insert(
            uuid.to_owned(),
            ZoomRecordingMeta {
                meeting_uuid: uuid.to_owned(),
                meeting_id,
                start_time: ts(start),
                duration_min: 30,
                files,
            },
        );
    }
    /// Scripts `meeting_in_account`.
    pub fn host_answers(&self, answer: Result<Option<bool>, IntegrationsError>) {
        *self.host.lock().unwrap() = Some(answer);
    }
    pub fn host_checks(&self) -> Vec<i64> {
        self.host_checks.lock().unwrap().clone()
    }
    pub fn remove(&self, uuid: &str) {
        self.recordings.lock().unwrap().remove(uuid);
    }
    pub fn download_count(&self) -> usize {
        self.downloads.lock().unwrap().len()
    }
}

#[async_trait]
impl ZoomRecordings for FakeZoom {
    async fn recording(
        &self,
        _cx: &Ctx,
        meeting_uuid: &str,
    ) -> Result<ZoomRecordingRead, IntegrationsError> {
        self.reads.lock().unwrap().push(meeting_uuid.to_owned());
        Ok(match self.recordings.lock().unwrap().get(meeting_uuid) {
            Some(meta) => ZoomRecordingRead::Found(meta.clone()),
            None => ZoomRecordingRead::NotFound,
        })
    }

    async fn download(
        &self,
        _cx: &Ctx,
        meeting_uuid: &str,
        file_id: &str,
    ) -> Result<ByteStream, IntegrationsError> {
        self.downloads
            .lock()
            .unwrap()
            .push((meeting_uuid.to_owned(), file_id.to_owned()));
        match self
            .bodies
            .lock()
            .unwrap()
            .get(&(meeting_uuid.to_owned(), file_id.to_owned()))
        {
            Some(b) => Ok(chunks(b)),
            None => Err(IntegrationsError::NotFound),
        }
    }

    async fn meeting_in_account(
        &self,
        _cx: &Ctx,
        meeting_id: i64,
    ) -> Result<Option<bool>, IntegrationsError> {
        self.host_checks.lock().unwrap().push(meeting_id);
        self.host.lock().unwrap().clone().unwrap_or(Ok(None))
    }
}

// ---- Files ------------------------------------------------------------------------------

/// What `ingest` received.
#[derive(Debug, Clone)]
pub struct Ingested {
    pub draft: IngestDraft,
    pub bytes: u64,
    pub chunks: usize,
    pub sha256: String,
}

type Hook = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>;

#[derive(Default)]
pub struct FakeFiles {
    pub ingests: Mutex<Vec<Ingested>>,
    pub ready: Mutex<HashMap<(String, String), FileMeta>>,
    pub purged: Mutex<Vec<Uuid>>,
    /// Errors the next ingests answer, in order, after reading the first chunk.
    pub fail: Mutex<Vec<FilesError>>,
    /// Runs once, while the body is being consumed (after the first chunk).
    pub during: Mutex<Option<Hook>>,
    /// Runs once at the start of `ingest`, before any byte is read.
    pub before: Mutex<Option<Hook>>,
    pub attempts: Mutex<usize>,
    /// Files a purge leaves alone (a legal hold).
    pub held: Mutex<Vec<Uuid>>,
    /// What the next `purge_owner_prefix` calls answer, in order; an empty queue answers
    /// "nothing remains".
    pub prefix_answers: Mutex<Vec<Result<wrapt_files_api::PurgeProgress, FilesError>>>,
    /// The prefixes `purge_owner_prefix` was called with.
    pub prefix_calls: Mutex<Vec<String>>,
    /// How many purge calls answer `Unavailable` before purges work again.
    pub purge_failures: Mutex<usize>,
    /// Every `package_media` call, repeats included.
    pub packages: Mutex<Vec<MediaPackageDraft>>,
    /// The ready bundles by `(owner, package_ref)`.
    pub bundles: Mutex<HashMap<(String, String), PackagedMedia>>,
    /// Errors the next `package_media` calls answer, in order, before doing any work.
    pub package_fail: Mutex<Vec<FilesError>>,
    /// Errors the next `package_media` calls answer after the bundle was published.
    pub package_fail_after_publish: Mutex<Vec<FilesError>>,
    /// Runs once while a bundle is being made (after the source was checked).
    pub package_during: Mutex<Option<Hook>>,
    /// The probe duration of the next bundles, in milliseconds.
    pub probe_ms: Mutex<Option<u64>>,
    /// The probe duration by the size of the source file (wins over `probe_ms`).
    pub probe_by_size: Mutex<HashMap<u64, u64>>,
    /// Every grant: `(owner, prefix, ttl)`.
    pub grants: Mutex<Vec<(String, String, std::time::Duration)>>,
    /// The grant tokens' issue moments by prefix (the authorization moment for authorized grants).
    pub grant_issued: Mutex<Vec<(String, Timestamp)>>,
    /// When each prefix was last revoked (the revoking call's clock).
    pub revoked_at: Mutex<HashMap<String, Timestamp>>,
    /// The prefixes revoked, in order.
    pub revoked: Mutex<Vec<String>>,
    /// How many `revoke_media_grants` calls answer `Unavailable` before they work again.
    pub revoke_failures: Mutex<usize>,
    /// The toolchain `media_toolchain` reports: `(mode, available)`; unset means `none`.
    pub toolchain: Mutex<Option<(String, bool)>>,
}

pub fn bundle_of(owner: &str, package_ref: &str, n: usize, duration_ms: u64) -> PackagedMedia {
    PackagedMedia {
        file_id: Uuid::now_v7(),
        prefix: format!("meetings/meeting/{owner}/{package_ref}/a{n}/"),
        probe: MediaProbe {
            duration_ms,
            has_video: true,
            has_audio: true,
            width: Some(1280),
            height: Some(720),
            video_codec: Some("h264".to_owned()),
            audio_codec: Some("aac".to_owned()),
            remuxed: true,
        },
        size_bytes: 4096,
        segments: 3,
        has_thumbnails: true,
        has_peaks: true,
    }
}

pub fn meta_of(owner: &str, draft: &IngestDraft, bytes: u64, sha: &str, id: Uuid) -> FileMeta {
    FileMeta {
        id,
        owner_ref: owner.to_owned(),
        purpose: Purpose::Media,
        filename: draft.filename.clone(),
        content_type: "video/mp4".to_owned(),
        size_bytes: bytes,
        sha256: Some(sha.to_owned()),
        status: FileStatus::Ready,
        legal_hold: false,
        created_at: ts("2026-10-20T09:00:00Z"),
        created_by: Uuid::nil(),
        agent_ref: None,
        content_url: String::new(),
    }
}

impl FakeFiles {
    pub fn ingest_count(&self) -> usize {
        self.ingests.lock().unwrap().len()
    }
    pub fn attempt_count(&self) -> usize {
        *self.attempts.lock().unwrap()
    }
    pub fn package_count(&self) -> usize {
        self.packages.lock().unwrap().len()
    }
    pub fn bundle_count(&self) -> usize {
        self.bundles.lock().unwrap().len()
    }
    pub fn revoked_prefixes(&self) -> Vec<String> {
        self.revoked.lock().unwrap().clone()
    }
    /// Pretends a previous attempt published the bundle of this identity.
    pub fn preload_bundle(&self, owner: &str, package_ref: &str) -> PackagedMedia {
        let n = self.bundles.lock().unwrap().len() + 1;
        let bundle = bundle_of(owner, package_ref, n, 600_000);
        self.bundles
            .lock()
            .unwrap()
            .insert((owner.to_owned(), package_ref.to_owned()), bundle.clone());
        bundle
    }
    pub fn purged_ids(&self) -> Vec<Uuid> {
        self.purged.lock().unwrap().clone()
    }
    /// Pretends a previous attempt published the file of this identity.
    pub fn preload(&self, owner: &str, ingest_ref: &str, bytes: u64, id: Uuid) {
        let draft = IngestDraft {
            owner: owner.parse().unwrap(),
            purpose: Purpose::Media,
            artefact: "raw".into(),
            version: String::new(),
            filename: "source.mp4".into(),
            declared_size: None,
            max_bytes: u64::MAX,
            retention_class: Some("raw".into()),
        };
        self.ready.lock().unwrap().insert(
            (owner.to_owned(), ingest_ref.to_owned()),
            meta_of(owner, &draft, bytes, "00", id),
        );
    }
}

#[async_trait]
impl FilesService for FakeFiles {
    fn media_toolchain(&self) -> wrapt_files_api::MediaToolchainStatus {
        let (mode, available) = self
            .toolchain
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| ("none".to_owned(), false));
        wrapt_files_api::MediaToolchainStatus { mode, available }
    }

    async fn register_upload(
        &self,
        _: &Ctx,
        _: wrapt_files_api::RegisterUpload,
    ) -> Result<wrapt_files_api::UploadTicket, FilesError> {
        unimplemented!()
    }
    async fn upload(&self, _: &Ctx, _: Uuid) -> Result<wrapt_files_api::UploadState, FilesError> {
        unimplemented!()
    }
    async fn refresh_upload(
        &self,
        _: &Ctx,
        _: Uuid,
        _: Option<Vec<u32>>,
    ) -> Result<wrapt_files_api::UploadUrls, FilesError> {
        unimplemented!()
    }
    async fn complete_upload(
        &self,
        _: &Ctx,
        _: Uuid,
        _: Vec<wrapt_files_api::CompletedPart>,
    ) -> Result<FileMeta, FilesError> {
        unimplemented!()
    }
    async fn get(&self, _: &Ctx, _: Uuid) -> Result<FileMeta, FilesError> {
        unimplemented!()
    }
    async fn list_for_owner(
        &self,
        _: &Ctx,
        _: &wrapt_core::refs::Ref,
    ) -> Result<Vec<FileMeta>, FilesError> {
        unimplemented!()
    }
    async fn download_url(
        &self,
        _: &Ctx,
        _: Uuid,
    ) -> Result<wrapt_files_api::DownloadUrl, FilesError> {
        unimplemented!()
    }
    async fn delete(&self, _: &Ctx, _: Uuid) -> Result<(), FilesError> {
        unimplemented!()
    }
    async fn set_legal_hold(&self, _: &Ctx, _: Uuid, _: bool) -> Result<FileMeta, FilesError> {
        unimplemented!()
    }

    async fn ingest(
        &self,
        _cx: &Ctx,
        draft: IngestDraft,
        mut body: IngestBody,
    ) -> Result<FileMeta, FilesError> {
        *self.attempts.lock().unwrap() += 1;
        let before = self.before.lock().unwrap().take();
        if let Some(hook) = before {
            hook().await;
        }
        let owner = draft.owner.to_string();
        let identity = (owner.clone(), draft.ingest_ref());
        if let Some(found) = self.ready.lock().unwrap().get(&identity).cloned() {
            return Ok(found);
        }
        let mut total = 0u64;
        let mut n = 0usize;
        let mut hasher = Sha256::new();
        let mut hooked = false;
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(|_| FilesError::Unavailable)?;
            total += chunk.len() as u64;
            n += 1;
            hasher.update(&chunk);
            if total > draft.max_bytes {
                return Err(FilesError::TooLarge);
            }
            if !hooked {
                hooked = true;
                let hook = self.during.lock().unwrap().take();
                if let Some(hook) = hook {
                    hook().await;
                }
                let err = {
                    let mut fail = self.fail.lock().unwrap();
                    (!fail.is_empty()).then(|| fail.remove(0))
                };
                if let Some(e) = err {
                    return Err(e);
                }
            }
        }
        if draft.declared_size.is_some_and(|d| d != total) {
            return Err(FilesError::SizeMismatch);
        }
        let sha: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let meta = meta_of(&owner, &draft, total, &sha, Uuid::now_v7());
        self.ready.lock().unwrap().insert(identity, meta.clone());
        self.ingests.lock().unwrap().push(Ingested {
            draft,
            bytes: total,
            chunks: n,
            sha256: sha,
        });
        Ok(meta)
    }

    async fn ingested(
        &self,
        _cx: &Ctx,
        owner: &wrapt_core::refs::Ref,
        ingest_ref: &str,
    ) -> Result<Option<FileMeta>, FilesError> {
        Ok(self
            .ready
            .lock()
            .unwrap()
            .get(&(owner.to_string(), ingest_ref.to_owned()))
            .cloned())
    }

    async fn purge(&self, _cx: &Ctx, file_id: Uuid) -> Result<PurgeOutcome, FilesError> {
        {
            let mut failures = self.purge_failures.lock().unwrap();
            if *failures > 0 {
                *failures -= 1;
                return Err(FilesError::Unavailable);
            }
        }
        if self.held.lock().unwrap().contains(&file_id) {
            return Ok(PurgeOutcome::Held);
        }
        self.purged.lock().unwrap().push(file_id);
        self.bundles
            .lock()
            .unwrap()
            .retain(|_, bundle| bundle.file_id != file_id);
        Ok(PurgeOutcome::Purged)
    }

    async fn purge_owner_prefix(
        &self,
        _cx: &Ctx,
        prefix: &str,
    ) -> Result<wrapt_files_api::PurgeProgress, FilesError> {
        self.prefix_calls.lock().unwrap().push(prefix.to_owned());
        let mut answers = self.prefix_answers.lock().unwrap();
        if answers.is_empty() {
            Ok(wrapt_files_api::PurgeProgress {
                remaining: 0,
                held: 0,
            })
        } else {
            answers.remove(0)
        }
    }

    async fn package_media(
        &self,
        _cx: &Ctx,
        draft: MediaPackageDraft,
    ) -> Result<PackagedMedia, FilesError> {
        self.packages.lock().unwrap().push(draft.clone());
        {
            let mut fail = self.package_fail.lock().unwrap();
            if !fail.is_empty() {
                return Err(fail.remove(0));
            }
        }
        let identity = (draft.owner.to_string(), draft.package_ref.clone());
        if let Some(found) = self.bundles.lock().unwrap().get(&identity).cloned() {
            return Ok(found);
        }
        let during = self.package_during.lock().unwrap().take();
        if let Some(hook) = during {
            hook().await;
        }
        let source_size = self
            .ready
            .lock()
            .unwrap()
            .values()
            .find(|m| m.id == draft.source_file_id)
            .map(|m| m.size_bytes);
        let by_size = source_size.and_then(|s| self.probe_by_size.lock().unwrap().get(&s).copied());
        let duration = by_size
            .or(*self.probe_ms.lock().unwrap())
            .unwrap_or(600_000);
        let n = self.bundles.lock().unwrap().len() + 1;
        let bundle = bundle_of(&identity.0, &identity.1, n, duration);
        self.bundles
            .lock()
            .unwrap()
            .insert(identity, bundle.clone());
        let err = {
            let mut fail = self.package_fail_after_publish.lock().unwrap();
            (!fail.is_empty()).then(|| fail.remove(0))
        };
        match err {
            Some(e) => Err(e),
            None => Ok(bundle),
        }
    }

    async fn packaged(
        &self,
        _cx: &Ctx,
        owner: &wrapt_core::refs::Ref,
        package_ref: &str,
    ) -> Result<Option<PackagedMedia>, FilesError> {
        Ok(self
            .bundles
            .lock()
            .unwrap()
            .get(&(owner.to_string(), package_ref.to_owned()))
            .cloned())
    }

    async fn media_grant(
        &self,
        cx: &Ctx,
        owner_ref: &wrapt_core::refs::Ref,
        prefix: &str,
        ttl: std::time::Duration,
    ) -> Result<MediaGrant, FilesError> {
        let n = {
            let mut grants = self.grants.lock().unwrap();
            grants.push((owner_ref.to_string(), prefix.to_owned(), ttl));
            grants.len()
        };
        Ok(MediaGrant {
            base_url: format!("/api/v1/media/g/fake{n}/"),
            expires_at: Timestamp::from_jiff(
                cx.now().as_jiff() + jiff::SignedDuration::try_from(ttl).unwrap(),
            ),
            cookies: Vec::new(),
        })
    }

    async fn media_grant_authorized(
        &self,
        cx: &Ctx,
        owner_ref: &wrapt_core::refs::Ref,
        prefix: &str,
        ttl: std::time::Duration,
        authorized_at: Timestamp,
    ) -> Result<MediaGrant, FilesError> {
        self.grant_issued
            .lock()
            .unwrap()
            .push((prefix.to_owned(), authorized_at));
        self.media_grant(cx, owner_ref, prefix, ttl).await
    }

    async fn revoke_media_grants(&self, cx: &Ctx, prefixes: &[String]) -> Result<(), FilesError> {
        {
            let mut failures = self.revoke_failures.lock().unwrap();
            if *failures > 0 {
                *failures -= 1;
                return Err(FilesError::Unavailable);
            }
        }
        self.revoked
            .lock()
            .unwrap()
            .extend(prefixes.iter().cloned());
        let mut at = self.revoked_at.lock().unwrap();
        for prefix in prefixes {
            at.insert(prefix.clone(), cx.now());
        }
        Ok(())
    }
}

// ---- Privacy ----------------------------------------------------------------------------

/// Consent rows as the privacy service stores them: a repeated idempotency key stores nothing
/// and answers the first row's id.
#[derive(Default)]
pub struct FakePrivacy {
    pub consents: Mutex<Vec<ConsentDraft>>,
    keys: Mutex<HashMap<String, Uuid>>,
    /// Subjects whose next write fails once.
    pub fail_once: Mutex<Vec<String>>,
    /// Entities under a legal hold (C15).
    pub held_ids: Mutex<Vec<Uuid>>,
    /// Every `held` question, in order.
    pub asked: Mutex<Vec<Vec<Uuid>>>,
    /// Addresses an erasure request has tombstoned.
    pub tombstoned: Mutex<Vec<String>>,
}

#[async_trait]
impl PrivacyService for FakePrivacy {
    async fn is_tombstoned(
        &self,
        _: &Ctx,
        kind: IdentifierKind,
        value: &str,
    ) -> Result<bool, PrivacyError> {
        Ok(kind == IdentifierKind::Email
            && self
                .tombstoned
                .lock()
                .unwrap()
                .iter()
                .any(|e| e.eq_ignore_ascii_case(value)))
    }
    async fn held(&self, _: &Ctx, ids: &[Uuid]) -> Result<Vec<Uuid>, PrivacyError> {
        self.asked.lock().unwrap().push(ids.to_vec());
        let held = self.held_ids.lock().unwrap();
        Ok(ids.iter().copied().filter(|i| held.contains(i)).collect())
    }
    async fn record_consent(&self, _: &Ctx, draft: ConsentDraft) -> Result<Uuid, PrivacyError> {
        {
            let mut fail = self.fail_once.lock().unwrap();
            if let Some(i) = fail.iter().position(|s| *s == draft.subject_ref) {
                fail.remove(i);
                return Err(PrivacyError::Unavailable("fictional outage".to_owned()));
            }
        }
        if let Some(key) = &draft.idempotency_key {
            let mut keys = self.keys.lock().unwrap();
            if let Some(id) = keys.get(key) {
                return Ok(*id);
            }
            let id = Uuid::now_v7();
            keys.insert(key.clone(), id);
            self.consents.lock().unwrap().push(draft);
            return Ok(id);
        }
        self.consents.lock().unwrap().push(draft);
        Ok(Uuid::now_v7())
    }
    async fn consents(&self, _: &Ctx, _: &str) -> Result<Vec<Consent>, PrivacyError> {
        Ok(Vec::new())
    }
}

// ---- fixture helpers --------------------------------------------------------------------

use wrapt_integrations_api::events::{
    GOOGLE_MEET_RECORDING_SYNCED, GoogleMeetRecording, GoogleMeetRecordingSyncedV1,
    ZOOM_RECORDING_SYNCED, ZoomRecordingFileV1, ZoomRecordingSyncedV1,
};

use super::Fx;
use super::google::connection_of;

/// One Meet recording as the stream reports it.
#[derive(Clone)]
pub struct MeetRec {
    pub name: String,
    pub code: Option<String>,
    pub conf_start: String,
    pub conf_end: String,
    pub start: String,
    pub end: String,
    pub file: String,
}

impl MeetRec {
    /// A recording `n` of the conference `code` between `start` and `end`.
    pub fn new(n: u32, code: &str, start: &str, end: &str) -> Self {
        Self {
            name: format!("conferenceRecords/c{n}/recordings/r{n}"),
            code: Some(code.to_owned()),
            conf_start: start.to_owned(),
            conf_end: end.to_owned(),
            start: start.to_owned(),
            end: end.to_owned(),
            file: format!("drive-file-{n}"),
        }
    }
}

pub fn zoom_event_file(
    id: &str,
    recording_type: &str,
    file_type: &str,
    size: u64,
    start: &str,
    end: &str,
) -> ZoomRecordingFileV1 {
    ZoomRecordingFileV1 {
        id: id.to_owned(),
        recording_type: Some(recording_type.to_owned()),
        file_type: file_type.to_owned(),
        file_extension: Some(file_type.to_owned()),
        file_size: size,
        recording_start: Some(ts(start)),
        recording_end: Some(ts(end)),
    }
}

/// A row of `meetings.recording`.
#[derive(Debug, sqlx::FromRow)]
pub struct RecRow {
    pub id: Uuid,
    pub meeting_id: Option<Uuid>,
    pub provider: String,
    pub provider_ref: String,
    pub conference_key: String,
    pub status: String,
    pub skip_reason: Option<String>,
    pub failure_reason: Option<String>,
    pub file_id: Option<Uuid>,
    pub size_bytes: Option<i64>,
    pub duration_ms: Option<i64>,
    pub attempts: i64,
    pub generation: i64,
    pub purge_reason: Option<String>,
    pub purge_due_at: Option<Timestamp>,
    pub provider_file_id: String,
    pub consent_recorded_at: Option<Timestamp>,
}

impl Fx {
    /// A live calendar meeting of `conference_key` scheduled from `start` to `end`, owned by Ada
    /// (who is also its organiser).
    pub async fn recording_meeting(&self, key: &str, start: &str, end: &str) -> Uuid {
        let id = self.calendar_meeting("Fictional room", start).await;
        sqlx::query(
            "UPDATE meetings.meeting SET conference_key = $2, scheduled_start = $3, \
               scheduled_end = $4, organiser_email = 'ada@wrapt.example' WHERE id = $1",
        )
        .bind(id)
        .bind(key)
        .bind(ts(start))
        .bind(ts(end))
        .execute(self.test.admin())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO meetings.participant (id, meeting_id, display_name, email, user_id, internal, role) \
             VALUES ($1, $2, 'Ada Example', 'ada@wrapt.example', $3, true, 'organiser')",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(super::user(1).as_uuid())
        .execute(self.test.admin())
        .await
        .unwrap();
        id
    }

    /// Emits `integrations.google_meet_recording.synced` as user `owner`'s connection.
    pub async fn emit_meet(&self, owner: u128, r: &MeetRec) {
        let payload = GoogleMeetRecordingSyncedV1 {
            connection_id: connection_of(owner),
            owner_user_id: super::user(owner).as_uuid(),
            recording: GoogleMeetRecording {
                name: r.name.clone(),
                conference_record: r.name.split("/recordings/").next().unwrap().to_owned(),
                space: "spaces/s1".to_owned(),
                meeting_code: r.code.clone(),
                conference_start: ts(&r.conf_start),
                conference_end: ts(&r.conf_end),
                start: ts(&r.start),
                end: ts(&r.end),
                drive_file_id: r.file.clone(),
            },
        };
        self.emit_integration(
            GOOGLE_MEET_RECORDING_SYNCED,
            &format!(
                "google:sub{owner}:meet_recording:{}",
                r.name.replace('/', "-")
            ),
            &payload,
        )
        .await;
    }

    /// Emits `integrations.zoom_recording.synced` through the org connection.
    pub async fn emit_zoom(
        &self,
        uuid: &str,
        meeting_id: i64,
        start: &str,
        files: Vec<ZoomRecordingFileV1>,
    ) {
        let payload = ZoomRecordingSyncedV1 {
            connection_id: zoom_connection(),
            meeting_uuid: uuid.to_owned(),
            meeting_id,
            start_time: ts(start),
            files,
        };
        self.emit_integration(
            ZOOM_RECORDING_SYNCED,
            &format!("zoom:org:recording:{}", uuid.replace(['/', '='], "-")),
            &payload,
        )
        .await;
    }

    /// Events, consumers and jobs once, the clock not moving.
    pub async fn pump(&self) {
        self.drain_events().await;
        self.drain_jobs_now().await;
    }

    /// As [`pump`](Self::pump), returning the drain report.
    pub async fn pump_report(&self) -> wrapt_testkit::jobs::DrainReport {
        self.drain_events().await;
        self.drain_jobs_now().await
    }

    /// The consumer runs; the fetch jobs stay queued.
    pub async fn ingest_only(&self) {
        self.drain_events().await;
    }

    pub async fn recs(&self) -> Vec<RecRow> {
        sqlx::query_as(
            "SELECT id, meeting_id, provider, provider_ref, conference_key, status, skip_reason, \
               failure_reason, file_id, size_bytes, duration_ms, attempts, generation, \
               purge_reason, purge_due_at, provider_file_id, consent_recorded_at \
             FROM meetings.recording ORDER BY started_at, provider_ref",
        )
        .fetch_all(self.test.admin())
        .await
        .unwrap()
    }

    pub async fn rec(&self, provider_ref: &str) -> RecRow {
        sqlx::query_as(
            "SELECT id, meeting_id, provider, provider_ref, conference_key, status, skip_reason, \
               failure_reason, file_id, size_bytes, duration_ms, attempts, generation, \
               purge_reason, purge_due_at, provider_file_id, consent_recorded_at \
             FROM meetings.recording WHERE provider_ref = $1",
        )
        .bind(provider_ref)
        .fetch_one(self.test.admin())
        .await
        .unwrap()
    }

    /// A recording row inserted directly, bound to `meeting`.
    pub async fn insert_recording(
        &self,
        meeting: Uuid,
        n: u32,
        status: &str,
        file: Option<Uuid>,
        ended_at: &str,
    ) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO meetings.recording (id, meeting_id, provider, provider_ref, conference_key, \
               started_at, ended_at, provider_file_id, status, file_id, size_bytes, stored_at, \
               first_seen_at, created_at, updated_at) \
             VALUES ($1, $2, 'meet_native', $3, 'meet:abc-defg-hij', $4::timestamptz - interval '30 minutes', \
               $4, $5, $6, $7, 1024, $4, $4, $4, $4)",
        )
        .bind(id)
        .bind(meeting)
        .bind(format!("conferenceRecords/c{n}/recordings/r{n}"))
        .bind(ts(ended_at))
        .bind(format!("drive-file-{n}"))
        .bind(status)
        .bind(file)
        .execute(self.test.admin())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO meetings.recording_source (recording_id, connection_id, owner_user_id, seen_at) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(id)
        .bind(super::google::connection_of(1))
        .bind(super::user(1).as_uuid())
        .bind(ts(ended_at))
        .execute(self.test.admin())
        .await
        .unwrap();
        id
    }

    /// Whether the meeting has a recording being fetched or stored (the media class input).
    pub async fn has_media(&self, meeting: Uuid) -> bool {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM meetings.recording \
             WHERE meeting_id = $1 AND status IN ('fetching', 'stored'))",
        )
        .bind(meeting)
        .fetch_one(self.test.admin())
        .await
        .unwrap()
    }

    pub async fn count_where(&self, table: &str, condition: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM meetings.{table} WHERE {condition}"
        )))
        .fetch_one(self.test.admin())
        .await
        .unwrap()
    }

    /// One run of the recordings sweep, then the jobs it queued.
    pub async fn run_sweep(&self) {
        self.enqueue(wrapt_meetings::RECORDINGS_SWEEP_KIND, serde_json::json!({}))
            .await;
        self.drain_jobs_now().await;
    }

    /// One run of the daily Google reconnect prompt.
    pub async fn run_reconnect(&self) {
        self.enqueue(wrapt_meetings::RECONNECT_GOOGLE_KIND, serde_json::json!({}))
            .await;
        self.drain_jobs_now().await;
    }

    /// Runs a statement as the table owner.
    pub async fn sql(&self, sql: &str, bind: Uuid) {
        sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
            .bind(bind)
            .execute(self.test.admin())
            .await
            .unwrap();
    }
}

pub fn zoom_connection() -> Uuid {
    Uuid::from_u128(0x00d0_0001)
}
