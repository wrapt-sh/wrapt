//! Zoom's JSON objects, reduced to what the connector uses. A meeting's topic, host id and the
//! share and play links have no field here: they are never read, so they cannot reach an item,
//! an event or a log. The download URL is read (the download needs it) but never printed.

use std::fmt;

use serde::{Deserialize, Deserializer};
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::zoom::{ZoomRecordingFile, ZoomRecordingMeta};

/// `GET /users`: one page.
#[derive(Debug, Deserialize)]
pub struct UsersPage {
    /// The users of the page (their ids only).
    #[serde(default)]
    pub users: Vec<WireUser>,
    /// The token of the next page; empty on the last.
    #[serde(default)]
    pub next_page_token: Option<String>,
}

/// A Zoom user: the id is all that is read.
#[derive(Debug, Deserialize)]
pub struct WireUser {
    /// The user id.
    pub id: String,
}

/// `GET /users/{id}/recordings`: one page.
#[derive(Debug, Deserialize)]
pub struct RecordingsPage {
    /// The meeting instances of the page.
    #[serde(default)]
    pub meetings: Vec<WireMeeting>,
    /// The token of the next page; empty on the last.
    #[serde(default)]
    pub next_page_token: Option<String>,
}

fn int_or_string<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Either {
        Int(i64),
        Text(String),
    }
    match Either::deserialize(d)? {
        Either::Int(n) => Ok(n),
        Either::Text(s) => s.trim().parse().map_err(serde::de::Error::custom),
    }
}

/// A meeting instance with its recording files.
#[derive(Deserialize)]
pub struct WireMeeting {
    /// The instance's UUID.
    pub uuid: String,
    /// The meeting's numeric id.
    #[serde(deserialize_with = "int_or_string")]
    pub id: i64,
    /// When the instance started.
    pub start_time: String,
    /// The duration in minutes.
    #[serde(default)]
    pub duration: u32,
    /// The files of the recording.
    #[serde(default)]
    pub recording_files: Vec<WireFile>,
}

impl fmt::Debug for WireMeeting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WireMeeting").finish_non_exhaustive()
    }
}

/// One recording file.
#[derive(Deserialize)]
pub struct WireFile {
    /// The file id.
    #[serde(default)]
    pub id: String,
    /// `MP4`, `M4A`, `TRANSCRIPT`, `CHAT`, `TIMELINE`, `CC`, ...
    #[serde(default)]
    pub file_type: String,
    /// The extension (`MP4`, `VTT`, ...).
    #[serde(default)]
    pub file_extension: Option<String>,
    /// `shared_screen_with_speaker_view`, `audio_only`, ...
    #[serde(default)]
    pub recording_type: Option<String>,
    /// The size in bytes (absent while processing).
    #[serde(default)]
    pub file_size: Option<u64>,
    /// `completed` or `processing`.
    #[serde(default)]
    pub status: String,
    /// When the file's recording started.
    #[serde(default)]
    pub recording_start: Option<String>,
    /// When the file's recording ended.
    #[serde(default)]
    pub recording_end: Option<String>,
    /// The download link (a bearer-protected URL; never printed).
    #[serde(default)]
    pub download_url: Option<String>,
}

impl fmt::Debug for WireFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WireFile")
            .field("id", &self.id)
            .field("file_type", &self.file_type)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

fn time(text: Option<&str>) -> Option<Timestamp> {
    text?
        .parse::<jiff::Timestamp>()
        .ok()
        .map(Timestamp::from_jiff)
}

impl WireFile {
    /// Whether this is a video file (`MP4`).
    #[must_use]
    pub fn is_mp4(&self) -> bool {
        self.file_type.eq_ignore_ascii_case("MP4")
    }

    /// Whether Zoom finished processing it.
    #[must_use]
    pub fn is_completed(&self) -> bool {
        self.status.eq_ignore_ascii_case("completed")
    }

    /// When the file's recording ended.
    #[must_use]
    pub fn end(&self) -> Option<Timestamp> {
        time(self.recording_end.as_deref())
    }

    /// When the file's recording started.
    #[must_use]
    pub fn start(&self) -> Option<Timestamp> {
        time(self.recording_start.as_deref())
    }

    /// The domain type (without the download URL).
    #[must_use]
    pub fn to_domain(&self) -> ZoomRecordingFile {
        ZoomRecordingFile {
            id: self.id.clone(),
            recording_type: self.recording_type.clone(),
            file_type: self.file_type.clone(),
            file_extension: self.file_extension.clone(),
            file_size: self.file_size.unwrap_or(0),
            status: self.status.clone(),
            recording_start: self.start(),
            recording_end: self.end(),
        }
    }
}

impl WireMeeting {
    /// When the instance started.
    #[must_use]
    pub fn start(&self) -> Option<Timestamp> {
        time(Some(&self.start_time))
    }

    /// The domain type, or `None` when the start time does not parse.
    #[must_use]
    pub fn to_domain(&self) -> Option<ZoomRecordingMeta> {
        Some(ZoomRecordingMeta {
            meeting_uuid: self.uuid.clone(),
            meeting_id: self.id,
            start_time: self.start()?,
            duration_min: self.duration,
            files: self
                .recording_files
                .iter()
                .map(WireFile::to_domain)
                .collect(),
        })
    }
}

/// The answer of the token endpoint.
#[derive(Deserialize)]
pub struct TokenReply {
    /// The access token.
    pub access_token: String,
    /// Seconds until it expires.
    #[serde(default)]
    pub expires_in: Option<i64>,
    /// The scopes, space separated.
    #[serde(default)]
    pub scope: Option<String>,
}

/// Zoom's error body: `{"code": 3001, "message": "..."}`.
#[derive(Debug, Deserialize)]
pub struct ErrorBody {
    /// Zoom's error code.
    #[serde(default)]
    pub code: Option<i64>,
}
