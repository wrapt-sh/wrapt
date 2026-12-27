//! Public REST DTOs (OpenAPI) and internal gateway/core DTOs (serde only), AG4 plan D5/D11.

use jiff::Timestamp;
use serde::{Deserialize, Deserializer, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::id::UserId;

use crate::{
    access::{Denial, SandboxRef, ThreadRole},
    claims::{Mode, TicketKind},
};

/// `POST /api/v1/threads/{key}/console/ticket`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
pub struct ConsoleTicketRequest {
    /// Initial tmux window, when requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    /// Requested maximum mode; the caller's role can only make it more restrictive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    /// Console by default, or SSH. Preview tickets are issued only by the preview-open route.
    #[serde(default, deserialize_with = "console_or_ssh")]
    #[schema(schema_with = ticket_kind_schema)]
    pub kind: TicketKind,
}

fn ticket_kind_schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
    utoipa::openapi::schema::ObjectBuilder::new()
        .schema_type(utoipa::openapi::schema::Type::String)
        .enum_values(Some(["console", "ssh"]))
        .default(Some(serde_json::json!("console")))
        .into()
}

fn console_or_ssh<'de, D: Deserializer<'de>>(deserializer: D) -> Result<TicketKind, D::Error> {
    match TicketKind::deserialize(deserializer)? {
        kind @ (TicketKind::Console | TicketKind::Ssh) => Ok(kind),
        TicketKind::Preview => Err(serde::de::Error::custom(
            "preview tickets use the preview-open route",
        )),
    }
}

/// A single-use, short-lived gateway ticket and its target URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ConsoleTicketResponse {
    /// Gateway WebSocket URL, ending in `/console` or `/ssh`.
    pub url: String,
    /// Single-use EdDSA JWT; treat as a credential.
    pub ticket: String,
    /// Ticket TTL in seconds, at most 60.
    pub expires_in: u32,
    /// Granted mode.
    pub mode: Mode,
}

/// `POST /api/v1/threads/{key}/ssh-cert` (OpenSSH Ed25519 keys only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SshCertRequest {
    /// OpenSSH public key; private key material never leaves the CLI.
    pub public_key: String,
}

/// Short-lived OpenSSH user certificate, principal `dev`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SshCertResponse {
    /// Signed OpenSSH user certificate.
    pub certificate: String,
    /// Start of validity, backdated for skew.
    #[schema(value_type = String, format = DateTime)]
    pub valid_after: Timestamp,
    /// End of validity (15 minutes from issue).
    #[schema(value_type = String, format = DateTime)]
    pub valid_before: Timestamp,
    /// SSH login principal (`dev`).
    pub principal: String,
    /// Audit key id (`@handle/TH-n`).
    pub key_id: String,
}

/// A private preview reported by the thread's current machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ConsolePreview {
    /// Dev-server destination port.
    pub port: u16,
    /// Owning process name, or `null` when unknown.
    pub process: Option<String>,
    /// Preview origin with a trailing slash.
    pub url: String,
    /// First report of this port on the current machine.
    #[schema(value_type = String, format = DateTime)]
    pub first_seen_at: Timestamp,
    /// Most recent report of this port on the current machine.
    #[schema(value_type = String, format = DateTime)]
    pub last_seen_at: Timestamp,
}

/// `GET /api/v1/threads/{key}/previews`: a bounded list, sorted by port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ConsolePreviewList {
    /// Previews of the current sandbox machine, with no pagination cursor.
    pub items: Vec<ConsolePreview>,
}

/// Required authorization level for one live connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Need {
    /// A visible thread, sufficient for previews.
    View,
    /// Read-only terminal access.
    ReadOnly,
    /// Terminal input or an SSH connection.
    Interactive,
}

/// One connection to re-authorize in the shared batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessCheck {
    /// Opaque gateway connection id, echoed in the result.
    pub id: String,
    /// Canonical thread key.
    pub thread_key: String,
    /// User authenticated by the gateway ticket.
    pub user_id: UserId,
    /// Access the connection requires.
    pub need: Need,
}

/// `POST /api/internal/console/access`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessCheckRequest {
    /// Every live connection requiring authorization.
    pub checks: Vec<AccessCheck>,
}

/// One result, correlated by the gateway's connection id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessCheckResult {
    /// Echoed connection id.
    pub id: String,
    /// Whether the required access is granted now.
    pub allowed: bool,
    /// Effective terminal mode, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    /// Current role on the visible thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<ThreadRole>,
    /// Current display handle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// Current sandbox incarnation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<SandboxRef>,
    /// Whether the thread is frozen.
    pub frozen: bool,
    /// Why access is denied, if the thread is visible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denial: Option<Denial>,
}

/// The shared batch access check answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessCheckResponse {
    /// Result for every requested connection id.
    pub results: Vec<AccessCheckResult>,
}

/// `POST /api/internal/console/tunnels`: authenticated certificate identity, never body-supplied
/// identity from an untrusted threadd message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelRegisterRequest {
    /// Stable sandbox id.
    pub sandbox_id: String,
    /// Canonical thread key.
    pub thread_key: String,
    /// Provider machine incarnation.
    pub machine_id: String,
}

/// The core's answer after validating and recording a tunnel incarnation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelRegisterResponse {
    /// Owning thread UUID.
    pub thread_id: Uuid,
    /// True only when this is the thread's current machine.
    pub current: bool,
}

/// `POST /api/internal/console/recordings`: immutable chunk metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingRegister {
    /// Recording UUIDv7, stable across its chunks.
    pub recording_id: Uuid,
    /// Canonical thread key.
    pub thread_key: String,
    /// Sandbox id taken from the tunnel's certificate.
    pub sandbox_id: String,
    /// Machine id taken from the tunnel's certificate.
    pub machine_id: String,
    /// Tmux window name.
    pub window: String,
    /// Tmux pane identifier (e.g. `%1`).
    pub pane: String,
    /// Monotonically increasing chunk number; zero contains the asciicast header.
    pub seq: u64,
    /// Chunk start time.
    pub started_at: Timestamp,
    /// Chunk end time.
    pub ended_at: Timestamp,
    /// Gzipped chunk length in bytes.
    pub bytes: u64,
    /// SHA-256 of the uploaded chunk, hexadecimal (64 characters).
    pub sha256: String,
}

/// Storage state of an immutable recording chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingState {
    /// Registered, waiting for a verified staging upload.
    Pending,
    /// Verified and published; retries never receive an upload URL.
    Ready,
}

/// An existing ready chunk, or a fresh staging destination for a pending chunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingRegisterResponse {
    /// Current chunk state.
    pub state: RecordingState,
    /// Presigned staging PUT URL, only when pending.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_url: Option<String>,
    /// Fresh staging object key, only when pending.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staging_key: Option<String>,
}

/// `POST /api/internal/console/recordings/{recording_id}/{seq}:complete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingComplete {
    /// Staging key whose size and SHA-256 the core must verify before publishing.
    pub staging_key: String,
}

/// Audit lifecycle transition of a console or SSH session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionEventType {
    /// Connection authorized and opened.
    Opened,
    /// Connection ended.
    Closed,
    /// A live console was downgraded to read-only.
    ModeChanged,
}

/// Session transports with connection metadata audits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionKind {
    /// Browser terminal.
    Console,
    /// SSH connection, including exec channels.
    Ssh,
}

/// `POST /api/internal/console/sessions`: connection metadata, never terminal input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEvent {
    /// Lifecycle transition.
    pub event: SessionEventType,
    /// Console or SSH.
    pub kind: SessionKind,
    /// Canonical thread key.
    pub thread_key: String,
    /// Authenticated user, used for audit attribution.
    pub user_id: UserId,
    /// Effective mode when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    /// Initial tmux window when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    /// Session start time.
    pub started_at: Timestamp,
    /// Session end time for a close event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<Timestamp>,
    /// Bytes sent by the user, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_in: Option<u64>,
    /// Bytes sent to the user, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_out: Option<u64>,
}

/// One detected non-system listening port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Port {
    /// Dev-server destination port.
    pub port: u16,
    /// Owning process name, for display.
    pub process: String,
}

/// `POST /api/internal/console/previews`: ports observed on an authenticated machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortsReport {
    /// Canonical thread key.
    pub thread_key: String,
    /// Sandbox id taken from the tunnel's certificate.
    pub sandbox_id: String,
    /// Provider machine id taken from the tunnel's certificate.
    pub machine_id: String,
    /// Current non-system listening ports.
    pub ports: Vec<Port>,
}

/// `GET /api/internal/console/ssh-ca`: public key delivered to the sandbox start environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshCaResponse {
    /// OpenSSH CA public key (never the CA private key).
    pub public_key: String,
}
