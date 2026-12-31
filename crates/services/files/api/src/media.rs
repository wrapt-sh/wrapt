//! Types of the media packaging and playback-grant seam (CC3 plan D2, D3, D4).
//!
//! A module that owns recordings (Meetings) hands [`FilesService::package_media`] a source file
//! it ingested earlier; Files remuxes or transcodes it into an HLS bundle under one key prefix,
//! and later issues [`MediaGrant`]s that let a browser read that prefix. All of it is for system
//! callers: the module authorizes its own readers first.
//!
//! [`FilesService::package_media`]: crate::FilesService::package_media

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_core::refs::Ref;

/// The only packaging profile version this release writes (`media/v1/...` keys).
pub const MEDIA_PROFILE_V1: u32 = 1;

/// The `FilesError::Conflict` text that means "no ffmpeg toolchain is configured or reachable".
///
/// A caller keeps the recording `stored` and retries later; see
/// [`FilesError::is_toolchain_unavailable`](crate::FilesError::is_toolchain_unavailable).
pub const TOOLCHAIN_UNAVAILABLE: &str = "toolchain_unavailable";

/// What a module asks [`FilesService::package_media`](crate::FilesService::package_media) to do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaPackageDraft {
    /// The entity that owns both the source and the bundle, e.g. `M-41`. Its files prefix is
    /// `<module>/<entity type>/<owner uuid>/`, so a bundle keeps working after the owner entity
    /// is merged into another one.
    pub owner: Ref,
    /// The ready media file (an earlier `ingest` under the same owner) to package.
    pub source_file_id: Uuid,
    /// The logical identity of the bundle under its owner: `media/v1/<name>`, where `<name>` is
    /// 1 to 128 characters of `a-z`, `0-9`, `.`, `_` and `-`. A ready bundle of this identity is
    /// returned again without repackaging.
    pub package_ref: String,
    /// The packaging profile; must be [`MEDIA_PROFILE_V1`].
    pub profile_version: u32,
}

/// What ffprobe found in the source and what the packaging made of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MediaProbe {
    /// The source duration in milliseconds.
    pub duration_ms: u64,
    /// The source has a video stream.
    pub has_video: bool,
    /// The source has an audio stream.
    pub has_audio: bool,
    /// The width of the packaged video, when there is video.
    pub width: Option<u32>,
    /// The height of the packaged video, when there is video.
    pub height: Option<u32>,
    /// The codec of the source video stream, e.g. `h264`.
    pub video_codec: Option<String>,
    /// The codec of the source audio stream, e.g. `aac`.
    pub audio_codec: Option<String>,
    /// The video was copied (`true`) rather than transcoded.
    pub remuxed: bool,
}

/// A bundle that is ready: one `files.object` row, many keys under [`PackagedMedia::prefix`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PackagedMedia {
    /// The id of the bundle row; pass it to [`FilesService::purge`](crate::FilesService::purge).
    pub file_id: Uuid,
    /// The key prefix, ending in `/`: `…/media/v1/<name>/<attempt>/`. `master.m3u8`, `video/`,
    /// `audio/`, `thumbs/`, `thumbs.vtt` and `peaks.json` live under it, as the available
    /// streams allow.
    pub prefix: String,
    /// The probe of the source.
    pub probe: MediaProbe,
    /// The total size of every object under the prefix.
    pub size_bytes: u64,
    /// How many media segments the video and audio playlists hold together.
    pub segments: u32,
    /// Whether `thumbs.vtt` and its sprites were written.
    pub has_thumbnails: bool,
    /// Whether `peaks.json` was written.
    pub has_peaks: bool,
}

/// A cookie a production grant asks the browser to hold (CloudFront signed cookies).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MediaCookie {
    /// The cookie name.
    pub name: String,
    /// The cookie value.
    pub value: String,
}

/// Read access to one bundle prefix for a limited time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MediaGrant {
    /// The URL prefix every object of the bundle is read under, ending in `/`: append
    /// `master.m3u8`, `thumbs.vtt` or `peaks.json`. In development this is
    /// `/api/v1/media/g/<token>/`, an app-served origin that needs no cookie.
    pub base_url: String,
    /// When the grant stops working.
    pub expires_at: Timestamp,
    /// Cookies the client must send along (empty in development).
    pub cookies: Vec<MediaCookie>,
}

/// Which packaging toolchain the service runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MediaToolchainStatus {
    /// `none`, `process` or `docker`.
    pub mode: String,
    /// Whether packaging can be attempted (a toolchain is configured; Docker's image is named).
    pub available: bool,
}
