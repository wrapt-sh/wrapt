//! Contract of the platform `files` service (ADR-0014, SV2): attachments for any entity.
//!
//! This crate is the public face of the service. Modules (Tasks, Notes, ...) depend on it and
//! hold an `Arc<dyn FilesService>`; the SPA's client generator reads its DTOs. It depends only
//! on `wrapt-core`, `wrapt-authz` (for [`Visibility`](wrapt_authz::Visibility) in
//! [`Owner`]), `serde`, `utoipa`, `schemars` and `async-trait` (ADR-0002), never on the
//! database, the HTTP stack or the S3 client.
//!
//! * [`dto`]: request and response bodies of the upload API (snake_case on the wire);
//! * [`error`]: [`FilesError`] and its mapping to ADR-0004 error codes;
//! * [`events`]: payloads of `files.file.uploaded` and `files.file.removed`;
//! * [`policy`]: the owner seam, [`AttachmentPolicy`], that the module owning an entity
//!   implements to narrow the platform's base check;
//! * [`limits`]: ADR-0014's size and lifetime constants.
#![warn(missing_docs)]

pub mod dto;
pub mod error;
pub mod events;
pub mod limits;
pub mod media;
pub mod policy;
mod records;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::refs::Ref;

pub use dto::{
    CompleteUpload, CompletedPart, ContentBody, DownloadUrl, FileContent, FileMeta, FileStatus,
    IngestBody, IngestDraft, PartUrl, PurgeOutcome, PurgeProgress, Purpose, RefreshUpload,
    RegisterUpload, UploadMode, UploadState, UploadTicket, UploadUrls, UploadedPart,
};
pub use error::{FilesError, PolicyDenial};
pub use events::{FileRemovedV1, FileUploadedV1};
pub use limits::{
    ATTACHMENT_LIMIT_BYTES, DOWNLOAD_TTL_S, LARGE_PART_SIZE_BYTES, LARGE_UPLOAD_THRESHOLD_BYTES,
    MAX_PARTS, MIN_PART_SIZE_BYTES, PART_SIZE_BYTES, SINGLE_UPLOAD_LIMIT_BYTES, UPLOAD_TTL_S,
    UPLOAD_URL_TTL_S,
};
pub use media::{
    MEDIA_PROFILE_V1, MediaCookie, MediaGrant, MediaPackageDraft, MediaProbe, MediaToolchainStatus,
    PackagedMedia, TOOLCHAIN_UNAVAILABLE,
};
pub use policy::{
    AttachmentAction, AttachmentPolicies, AttachmentPolicy, BaseRules, Owner,
    RemoteAttachmentPolicy, UploadFacts, serve_attachment_policy,
};
pub use records::{OwnerErasure, RecordFiles, RemoteRecordFiles, serve_record_files};

/// The module name: the first segment of the service's event types and the schema name.
pub const MODULE: &str = "files";

/// The files service. Every method authorizes the caller itself: the platform's base check on
/// the owner entity, then the owner module's [`AttachmentPolicy`] (plan D3).
#[wrapt_core::contract(remote = "files")]
#[async_trait]
pub trait FilesService: Send + Sync {
    /// Registers an upload for the entity `req.owner_ref` and returns presigned URLs.
    async fn register_upload(
        &self,
        cx: &Ctx,
        req: RegisterUpload,
    ) -> Result<UploadTicket, FilesError>;

    /// Reads the state of a pending upload (resume); the creator only.
    async fn upload(&self, cx: &Ctx, upload_id: Uuid) -> Result<UploadState, FilesError>;

    /// Issues fresh URLs for the given parts (default: every part not yet uploaded).
    async fn refresh_upload(
        &self,
        cx: &Ctx,
        upload_id: Uuid,
        parts: Option<Vec<u32>>,
    ) -> Result<UploadUrls, FilesError>;

    /// Verifies and publishes an upload. `parts` is required for multipart, refused for single.
    /// Completing twice answers the same file.
    async fn complete_upload(
        &self,
        cx: &Ctx,
        upload_id: Uuid,
        parts: Vec<CompletedPart>,
    ) -> Result<FileMeta, FilesError>;

    /// Reads the metadata of a ready file.
    async fn get(&self, cx: &Ctx, file_id: Uuid) -> Result<FileMeta, FilesError>;

    /// Lists the ready files of an owner entity, oldest first.
    async fn list_for_owner(&self, cx: &Ctx, owner_ref: &Ref) -> Result<Vec<FileMeta>, FilesError>;

    /// A presigned download URL valid [`DOWNLOAD_TTL_S`] seconds from `cx.now()`.
    async fn download_url(&self, cx: &Ctx, file_id: Uuid) -> Result<DownloadUrl, FilesError>;

    /// Soft-deletes a file; `Conflict` under legal hold.
    async fn delete(&self, cx: &Ctx, file_id: Uuid) -> Result<(), FilesError>;

    /// Places or releases a legal hold (admin only, audited).
    async fn set_legal_hold(
        &self,
        cx: &Ctx,
        file_id: Uuid,
        hold: bool,
    ) -> Result<FileMeta, FilesError>;

    /// Streams `body` into the store as the file `draft` names and publishes it (system callers
    /// only, no activity event). The logical identity is `(owner, draft.ingest_ref())`: a ready
    /// file of that identity is returned without reading the body; a pending one is reused.
    /// Any error aborts this attempt's upload and leaves the file pending for a retry.
    ///
    /// The default answers `Unavailable`, for test doubles that do not ingest.
    async fn ingest(
        &self,
        _cx: &Ctx,
        _draft: IngestDraft,
        #[in_process = "a stream of bytes"] _body: IngestBody,
    ) -> Result<FileMeta, FilesError> {
        Err(FilesError::Unavailable)
    }

    /// The metadata and the bytes of a ready file, streamed, for a module that serves the file
    /// itself (system callers only; threads-composer TC6, ADR-0014). Any other principal
    /// answers `Forbidden`; a file that is not ready, was deleted or does not exist answers
    /// `NotFound`. No owner policy is applied: the calling module has authorized the read.
    /// The default answers `Unavailable`.
    #[in_process = "a stream of bytes"]
    async fn content(&self, _cx: &Ctx, _file_id: Uuid) -> Result<FileContent, FilesError> {
        Err(FilesError::Unavailable)
    }

    /// The ready file of an ingest identity (`<artefact>/<version>/<filename>`) under `owner`,
    /// if any (system callers only). The default answers `Unavailable`.
    async fn ingested(
        &self,
        _cx: &Ctx,
        _owner: &Ref,
        _ingest_ref: &str,
    ) -> Result<Option<FileMeta>, FilesError> {
        Err(FilesError::Unavailable)
    }

    /// Deletes a file and queues every key of it for immediate removal by `files.sweep`
    /// (system callers only). A legal hold keeps the file: [`PurgeOutcome::Held`]. Purging a
    /// purged file answers [`PurgeOutcome::Purged`]. The default answers `Unavailable`.
    async fn purge(&self, _cx: &Ctx, _file_id: Uuid) -> Result<PurgeOutcome, FilesError> {
        Err(FilesError::Unavailable)
    }

    /// Queues the purge of every file whose owner prefix starts with `prefix` (system callers
    /// only) and reports the progress. The owner prefix of a file is
    /// `<module>/<entity_type>/<owner_id>/` (ADR-0014, `files.object.owner_prefix`), so
    /// `meetings/meeting/` names every file owned by a meeting and `meetings/meeting/<id>/` one
    /// meeting's; `prefix` must end in `/`, so it never cuts a segment. Each such file that is
    /// not under legal hold is purged as by [`FilesService::purge`] (deleted at once, its keys
    /// queued for `files.sweep`). A file under legal hold stays and is counted in
    /// [`PurgeProgress::held`]. A file whose bytes the store has confirmed deleted, and a row
    /// that never held bytes, count as done. `remaining` counts the files whose bytes are not yet
    /// confirmed deleted, so it stays above 0 until the sweep has run; call again to poll.
    /// Idempotent. The default answers `Unavailable`.
    async fn purge_owner_prefix(
        &self,
        _cx: &Ctx,
        _prefix: &str,
    ) -> Result<PurgeProgress, FilesError> {
        Err(FilesError::Unavailable)
    }

    /// Packages the ready media file `draft.source_file_id` into an HLS bundle (system callers
    /// only). Idempotent by `(draft.owner, draft.package_ref)`: a ready bundle of that identity
    /// is returned without any work. A failed attempt leaves nothing behind and the next call
    /// starts a fresh attempt. Answers `Conflict("toolchain_unavailable")`
    /// ([`FilesError::is_toolchain_unavailable`]) when no ffmpeg toolchain is configured.
    ///
    /// The default answers `Unavailable`, for test doubles that do not package.
    async fn package_media(
        &self,
        _cx: &Ctx,
        _draft: MediaPackageDraft,
    ) -> Result<PackagedMedia, FilesError> {
        Err(FilesError::Unavailable)
    }

    /// The ready bundle of a package identity under `owner`, if any (system callers only). The
    /// lookup behind the idempotency of [`FilesService::package_media`]. The default answers
    /// `Unavailable`.
    async fn packaged(
        &self,
        _cx: &Ctx,
        _owner: &Ref,
        _package_ref: &str,
    ) -> Result<Option<PackagedMedia>, FilesError> {
        Err(FilesError::Unavailable)
    }

    /// Grants read access to `prefix` (a bundle prefix of `owner_ref`) for `ttl` (system callers
    /// only; the caller has authorized the human reader). The default answers `Unavailable`.
    async fn media_grant(
        &self,
        _cx: &Ctx,
        _owner_ref: &Ref,
        _prefix: &str,
        _ttl: std::time::Duration,
    ) -> Result<MediaGrant, FilesError> {
        Err(FilesError::Unavailable)
    }

    /// Like [`FilesService::media_grant`], for a caller that authorized the reader earlier, at
    /// `authorized_at`: the token is issued as of that moment (and expires `ttl` after it), so a
    /// revocation recorded after the authorization refuses it even when the token is minted later.
    /// `authorized_at` may not be in the future. The default answers `Unavailable`.
    async fn media_grant_authorized(
        &self,
        _cx: &Ctx,
        _owner_ref: &Ref,
        _prefix: &str,
        _ttl: std::time::Duration,
        _authorized_at: wrapt_core::Timestamp,
    ) -> Result<MediaGrant, FilesError> {
        Err(FilesError::Unavailable)
    }

    /// Ends every grant issued so far for each of `prefixes` (system callers only): they stop
    /// working at once, before any bytes are deleted. Grants issued afterwards are unaffected.
    /// The default answers `Unavailable`.
    async fn revoke_media_grants(&self, _cx: &Ctx, _prefixes: &[String]) -> Result<(), FilesError> {
        Err(FilesError::Unavailable)
    }

    /// Which packaging toolchain is configured, for the Recorder's health line. The default is
    /// `none`.
    #[in_process = "a line on the server's own page, read at once"]
    fn media_toolchain(&self) -> MediaToolchainStatus {
        MediaToolchainStatus {
            mode: "none".to_owned(),
            available: false,
        }
    }
}
