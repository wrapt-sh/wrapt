//! The types [`ZoomRecordings`](crate::domain::ZoomRecordings) returns (CC1b D7).

use serde::{Deserialize, Serialize};
use wrapt_core::time::Timestamp;

/// One file of a Zoom cloud recording, with its processing status. It never carries the download
/// URL (a short-lived secret-bearing link the connector reads fresh when it downloads).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoomRecordingFile {
    /// Zoom's file id.
    pub id: String,
    /// Zoom's `recording_type` (`shared_screen_with_speaker_view`, `audio_only`, ...).
    pub recording_type: Option<String>,
    /// Zoom's `file_type` (`MP4`, `M4A`, `TRANSCRIPT`, ...).
    pub file_type: String,
    /// Zoom's `file_extension`.
    pub file_extension: Option<String>,
    /// The size in bytes.
    pub file_size: u64,
    /// Zoom's `status` (`completed`, `processing`).
    pub status: String,
    /// When the file's recording started.
    pub recording_start: Option<Timestamp>,
    /// When the file's recording ended.
    pub recording_end: Option<Timestamp>,
}

/// A meeting instance's cloud recording as Meetings needs it: ids, times and files. It has no
/// topic, host or participant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoomRecordingMeta {
    /// The instance's UUID.
    pub meeting_uuid: String,
    /// The meeting's numeric id.
    pub meeting_id: i64,
    /// When the instance started.
    pub start_time: Timestamp,
    /// The duration Zoom reports, in minutes.
    pub duration_min: u32,
    /// Every file of the recording.
    pub files: Vec<ZoomRecordingFile>,
}

/// The answer to [`ZoomRecordings::recording`](crate::domain::ZoomRecordings::recording).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoomRecordingRead {
    /// The recording.
    Found(ZoomRecordingMeta),
    /// Deleted, expired or not in this account.
    NotFound,
    /// No Zoom connection on this server.
    NotConfigured,
}
