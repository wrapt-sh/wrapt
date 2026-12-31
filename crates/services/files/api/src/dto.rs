//! Request and response bodies of the upload API (plan D6). Wire names are snake_case.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::Timestamp;

/// Why a file exists: decides the checks done at completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    /// Any file attached to an entity.
    Attachment,
    /// A raster image (checked by content, not by the declared type).
    Image,
    /// A meeting recording or other video/audio ingested server-side by a module (system
    /// callers only); never uploaded or served through `/api/v1/files/*`, so it is left out of
    /// the `files.file.uploaded` v1 schema (that event never carries media) and out of the
    /// OpenAPI document (no REST response or accepted request carries it).
    #[schemars(skip)]
    Media,
}

// The OpenAPI schema is written by hand so that `media` stays out of it: utoipa cannot skip an
// enum variant, and no REST request or response carries `media` (it would read as a breaking
// change to clients that never see it).
impl utoipa::PartialSchema for Purpose {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        use utoipa::openapi::schema::{ObjectBuilder, SchemaType, Type};
        ObjectBuilder::new()
            .schema_type(SchemaType::new(Type::String))
            .description(Some(
                "Why a file exists: decides the checks done at completion.",
            ))
            .enum_values(Some(["attachment", "image"]))
            .into()
    }
}

impl ToSchema for Purpose {
    fn name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("Purpose")
    }
}

impl Purpose {
    /// The wire and database string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Attachment => "attachment",
            Self::Image => "image",
            Self::Media => "media",
        }
    }

    /// Reads the wire and database string.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "attachment" => Some(Self::Attachment),
            "image" => Some(Self::Image),
            "media" => Some(Self::Media),
            _ => None,
        }
    }
}

/// The state of a file record (`files.object.status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    /// Registered; the bytes are not verified or published yet.
    Pending,
    /// Verified and downloadable.
    Ready,
    /// Held back by a malware scan (reserved, unused in Phase 1).
    Quarantined,
    /// Removed, expired or erased: a tombstone.
    Deleted,
}

impl FileStatus {
    /// The wire and database string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Ready => "ready",
            Self::Quarantined => "quarantined",
            Self::Deleted => "deleted",
        }
    }

    /// Reads the wire and database string.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "pending" => Some(Self::Pending),
            "ready" => Some(Self::Ready),
            "quarantined" => Some(Self::Quarantined),
            "deleted" => Some(Self::Deleted),
            _ => None,
        }
    }
}

/// How the bytes travel to the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UploadMode {
    /// One presigned PUT (up to 100 MiB).
    Single,
    /// Several presigned part PUTs.
    Multipart,
}

impl UploadMode {
    /// The wire and database string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Multipart => "multipart",
        }
    }

    /// Reads the wire and database string.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "single" => Some(Self::Single),
            "multipart" => Some(Self::Multipart),
            _ => None,
        }
    }
}

/// The body of `POST /api/v1/files/uploads`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RegisterUpload {
    /// The file name as the user knows it (sanitised by the service).
    pub filename: String,
    /// The declared MIME type; the service sniffs the bytes and may override it.
    pub content_type: String,
    /// The size in bytes.
    pub size: u64,
    /// The SHA-256 of the content, 64 lowercase hex characters; single uploads only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Why the file is uploaded.
    pub purpose: Purpose,
    /// The reference of the entity the file belongs to, e.g. `T-205`.
    pub owner_ref: String,
}

/// One presigned URL: a PUT of part `n` (`n = 1` for a single upload).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PartUrl {
    /// The part number, from 1.
    pub n: u32,
    /// The presigned PUT URL, on the store's public origin.
    pub url: String,
}

/// The answer to `POST /api/v1/files/uploads`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UploadTicket {
    /// The upload id, which is also the file id.
    pub upload_id: Uuid,
    /// Single or multipart.
    pub mode: UploadMode,
    /// The size of every part but the last (for single: the declared size).
    pub part_size: u64,
    /// The URLs to PUT to.
    pub parts: Vec<PartUrl>,
    /// When the pending upload expires.
    pub expires_at: Timestamp,
}

/// A part the store holds for a pending upload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UploadedPart {
    /// The part number, from 1.
    pub n: u32,
    /// The store's ETag of the part, quotes included.
    pub etag: String,
    /// The part's size in bytes.
    pub size: u64,
}

/// The answer to `GET /api/v1/files/uploads/{id}` (resume).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UploadState {
    /// The upload id.
    pub upload_id: Uuid,
    /// The file id (equal to the upload id).
    pub file_id: Uuid,
    /// Single or multipart.
    pub mode: UploadMode,
    /// The file's status.
    pub status: FileStatus,
    /// The part size.
    pub part_size: u64,
    /// How many parts the upload has.
    pub part_count: u32,
    /// The parts already in the store (for single: part 1 once the object exists).
    pub uploaded_parts: Vec<UploadedPart>,
    /// When the pending upload expires.
    pub expires_at: Timestamp,
}

/// The body of `POST /api/v1/files/uploads/{id}:refresh`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RefreshUpload {
    /// The parts to issue fresh URLs for; absent means every part not yet uploaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parts: Option<Vec<u32>>,
}

/// The answer to `:refresh`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UploadUrls {
    /// The fresh URLs.
    pub parts: Vec<PartUrl>,
    /// When the pending upload expires.
    pub expires_at: Timestamp,
}

/// A part the client says it uploaded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompletedPart {
    /// The part number, from 1.
    pub n: u32,
    /// The ETag the store returned for the part.
    pub etag: String,
}

/// The body of `POST /api/v1/files/uploads/{id}:complete`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CompleteUpload {
    /// Every part with its ETag; required for multipart, refused for single.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parts: Option<Vec<CompletedPart>>,
}

/// A file, as the API returns it. Not an ADR-0004 entity: no key, version or `ETag`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct FileMeta {
    /// The file id.
    pub id: Uuid,
    /// The reference of the owning entity.
    pub owner_ref: String,
    /// Why the file exists.
    pub purpose: Purpose,
    /// The sanitised file name.
    pub filename: String,
    /// The sniffed content type.
    pub content_type: String,
    /// The size in bytes.
    pub size_bytes: u64,
    /// The SHA-256 as 64 hex characters, when known.
    pub sha256: Option<String>,
    /// The status.
    pub status: FileStatus,
    /// Whether a legal hold blocks deletion.
    pub legal_hold: bool,
    /// When the upload was registered.
    pub created_at: Timestamp,
    /// The accountable user.
    pub created_by: Uuid,
    /// The agent's subject ref when an agent acted.
    pub agent_ref: Option<String>,
    /// The path that redirects to the bytes, `/api/v1/files/{id}/content`.
    pub content_url: String,
}

/// A presigned download.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DownloadUrl {
    /// The presigned GET URL on the store's public origin.
    pub url: String,
    /// When the URL stops working.
    pub expires_at: Timestamp,
}

/// The bytes of a server-side ingest: a stream of chunks, read once.
pub type IngestBody = futures_core::stream::BoxStream<'static, std::io::Result<bytes::Bytes>>;

/// The bytes of a ready file, read once (see [`FileContent`]).
pub type ContentBody = IngestBody;

/// A ready file's metadata and its bytes as a stream, for module-internal streaming
/// ([`FilesService::content`](crate::FilesService::content), threads-composer TC6, ADR-0014).
pub struct FileContent {
    /// The file's metadata (its sniffed content type, size and name).
    pub meta: FileMeta,
    /// The bytes, `meta.size_bytes` long, streamed in bounded chunks.
    pub body: ContentBody,
}

impl std::fmt::Debug for FileContent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileContent")
            .field("meta", &self.meta)
            .finish_non_exhaustive()
    }
}

/// What a module asks [`FilesService::ingest`](crate::FilesService::ingest) to store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestDraft {
    /// The entity the file belongs to, e.g. `M-41`.
    pub owner: wrapt_core::refs::Ref,
    /// Why the file exists; only [`Purpose::Media`] is accepted.
    pub purpose: Purpose,
    /// The first path segment under the owner prefix, e.g. `raw`. `[a-z0-9._-]+`, no `..`.
    pub artefact: String,
    /// The second segment, e.g. `<recording id>-g1`. Part of the logical identity.
    pub version: String,
    /// The file name, e.g. `source.mp4`. The same character set.
    pub filename: String,
    /// The size the source declares; a different final count fails the ingest.
    pub declared_size: Option<u64>,
    /// The most bytes the ingest accepts; going over aborts it at once.
    pub max_bytes: u64,
    /// The retention class recorded on the published file, e.g. `raw`.
    pub retention_class: Option<String>,
}

impl IngestDraft {
    /// The logical identity of the ingest under its owner: `<artefact>/<version>/<filename>`.
    #[must_use]
    pub fn ingest_ref(&self) -> String {
        format!("{}/{}/{}", self.artefact, self.version, self.filename)
    }
}

/// How [`FilesService::purge`](crate::FilesService::purge) ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PurgeOutcome {
    /// The file is deleted and its bytes are queued for deletion (or already gone).
    Purged,
    /// A legal hold keeps the file; nothing changed.
    Held,
}

/// Where [`FilesService::purge_owner_prefix`](crate::FilesService::purge_owner_prefix) stands.
/// The two counts are disjoint; the purge is done when both are 0.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurgeProgress {
    /// Files under the prefix, not under legal hold, whose bytes the store has not yet confirmed
    /// deleted (`files.sweep` still has keys to delete for them).
    pub remaining: u64,
    /// Files under the prefix kept by a legal hold: not purged, and not skipped silently.
    pub held: u64,
}

#[cfg(test)]
mod tests {
    use super::Purpose;
    use utoipa::PartialSchema;

    /// `media` never crosses the REST API, so the OpenAPI enum must not list it (oasdiff would
    /// report a new response value as a breaking change); serde still reads and writes it.
    #[test]
    fn openapi_purpose_enum_omits_media() {
        let json = serde_json::to_value(Purpose::schema()).expect("schema serializes");
        assert_eq!(json["enum"], serde_json::json!(["attachment", "image"]));
        assert_eq!(
            serde_json::to_value(Purpose::Media).expect("serializes"),
            serde_json::json!("media")
        );
    }
}
