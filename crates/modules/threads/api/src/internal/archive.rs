//! Agent session files archived by the control plane (ADR-0052 decision 9, G8b).

use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::Timestamp;

use crate::ThreadAgent;

/// `POST /sandbox/{id}/session-archive`: one relay part of a session file. The control plane
/// forwards threadd's parts individually, within the platform's 1 MiB request limit. Every
/// POST carries [`super::IDEMPOTENCY_KEY`], distinct per part and retained on retries. A retry
/// of a successful POST is `409 conflict` with `completed_status: 200` (ADR-0004); read the
/// archive to retrieve the completed resource.
///
/// Parts may arrive out of order; identical duplicates are no-ops. All parts of an archive
/// must agree on metadata. A new archive id replaces unfinished uploads of that session;
/// each upload removes that thread's staging older than 24 hours. Once complete, the core
/// stores gzip bytes without decompressing them. `sha256` names the **uncompressed** file;
/// threadd verifies it on restore.
/// A stale generation is `409 stale_generation`; invalid metadata, encoding, gzip magic or
/// size is `422 validation_failed`. An invalid complete archive loses its staged parts.
/// Retention follows the thread's transcript (ADR-0019). Debug omits session id, path and content.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionArchivePart {
    /// The sandbox generation the sender runs under.
    pub generation: u64,
    /// The relay archive id, retained across retries and shared by every part.
    pub archive_id: Uuid,
    /// The agent whose configuration home contains the file: `claude` or `codex`.
    pub agent: ThreadAgent,
    /// The agent's session id, used to find the latest archive on restore.
    pub session_id: String,
    /// File path relative to `CLAUDE_CONFIG_DIR` or `CODEX_HOME`: at most 512 bytes, no leading
    /// `/` and no `..` component. Stored verbatim so restore recreates the same file.
    pub path: String,
    /// Exactly 64 lowercase hexadecimal characters over the uncompressed file.
    pub sha256: String,
    /// Zero-based part index, strictly less than `parts`.
    pub part: u32,
    /// Total number of parts: 1 through 64 inclusive.
    pub parts: u32,
    /// Non-empty slice of standard padded base64, at most 786,432 ASCII characters. `=` may
    /// occur only at the end of the last part. The joined gzip is at most 32 MiB decoded.
    pub content_b64: String,
}

impl fmt::Debug for SessionArchivePart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionArchivePart")
            .field("generation", &self.generation)
            .field("archive_id", &self.archive_id)
            .field("agent", &self.agent)
            .field("sha256", &self.sha256)
            .field("part", &self.part)
            .field("parts", &self.parts)
            .finish_non_exhaustive()
    }
}

/// The `200` answer to [`SessionArchivePart`]. While parts are missing, both flags are false.
/// A complete duplicate `(thread, sha256)` answers `complete = true, stored = false`; a new
/// row atomically replaces older archives of the same session. GET remains unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionArchivePartAck {
    /// Whether all parts were assembled into a valid archive.
    pub complete: bool,
    /// Whether a new archive row was stored.
    pub stored: bool,
    /// The sha256 from the request.
    pub sha256: String,
}

/// Query of `GET /sandbox/{id}/session-archive`. Unknown sandbox or session -> `404 not_found`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionArchiveQuery {
    /// The session to restore, within the sandbox's thread.
    pub session_id: String,
}

/// The latest archived file of the requested session, with its original relative path.
/// Debug output omits the session id, path and content. Never log the body.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionArchive {
    /// The agent that owns the file.
    pub agent: ThreadAgent,
    /// The agent's session id.
    pub session_id: String,
    /// File path relative to `CLAUDE_CONFIG_DIR` or `CODEX_HOME`, preserved from the upload.
    pub path: String,
    /// Lowercase sha256 over the uncompressed file.
    pub sha256: String,
    /// Standard padded base64 of the stored gzip bytes.
    pub content_b64: String,
    /// When the core stored this archive.
    pub created_at: Timestamp,
}

impl fmt::Debug for SessionArchive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionArchive")
            .field("agent", &self.agent)
            .field("sha256", &self.sha256)
            .field("created_at", &self.created_at)
            .finish_non_exhaustive()
    }
}
