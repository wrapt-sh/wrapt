//! Additional single-use gateway ticket claims (the identity service adds standard JWT claims).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Audience of console, SSH and preview tickets.
pub const AUDIENCE: &str = "console-gateway";

/// A ticket is bound to exactly one gateway transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum TicketKind {
    /// Browser terminal WebSocket.
    #[default]
    Console,
    /// Local OpenSSH proxy WebSocket; interactive access is required.
    Ssh,
    /// A private dev-server preview, bound to one port.
    Preview,
}

/// Effective console input access. Published as `ConsoleMode`: Tasks owns the component name
/// `Mode` (its creation mode), and utoipa keeps only one schema per name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[schema(as = ConsoleMode)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// The user may type and resize the shared window.
    Interactive,
    /// Output only; input bytes are ignored.
    ReadOnly,
}

/// Claims added to an EdDSA ticket with audience [`AUDIENCE`]. Wire field names are deliberate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsoleClaims {
    /// Canonical thread key, e.g. `TH-1`.
    pub thr: String,
    /// Sandbox id at issue time.
    pub sbx: String,
    /// Transport this ticket may open.
    pub knd: TicketKind,
    /// Maximum mode allowed by this ticket.
    pub mode: Mode,
    /// Initial tmux window, when requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub win: Option<String>,
    /// User handle for display by the database-less gateway, e.g. `@mo`.
    pub hdl: String,
    /// Required destination port on preview tickets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}
