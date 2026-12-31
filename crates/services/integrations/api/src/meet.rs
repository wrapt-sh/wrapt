//! The types [`GoogleMeetRecordings`](crate::domain::GoogleMeetRecordings) returns (CC1b D6).

use std::io;

use bytes::Bytes;
use futures_core::stream::BoxStream;
use serde::{Deserialize, Serialize};

/// A streamed body: the same type as `wrapt_files_api::IngestBody`, so Meetings can hand one
/// service's stream to the other without copying.
pub type ByteStream = BoxStream<'static, io::Result<Bytes>>;

/// What Drive says about a recording's file. It never carries the file's name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriveFileMeta {
    /// The size in bytes, when Drive says (a file without content has none).
    pub size: Option<u64>,
    /// The MIME type (`video/mp4`).
    pub mime_type: String,
    /// The MD5 checksum, when Drive says.
    pub md5: Option<String>,
    /// The video's duration in milliseconds, when Drive has processed the file.
    pub duration_ms: Option<u64>,
    /// Whether the file is in the trash.
    pub trashed: bool,
}

/// The answer to [`GoogleMeetRecordings::drive_file`](crate::domain::GoogleMeetRecordings::drive_file).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriveFileRead {
    /// The file.
    Found(DriveFileMeta),
    /// Deleted, or not visible to the connection.
    NotFound,
    /// The grant lacks the Drive scope or the file's owner withdrew access.
    Forbidden,
    /// No Google client on this server.
    NotConfigured,
}
