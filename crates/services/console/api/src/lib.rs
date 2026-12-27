//! The console contract (ADR-0053, AG4): the Threads access seam, ticket claims, browser frames,
//! REST/internal DTOs and private preview host grammar. Linked by the core console service, app,
//! gateway, CLI and Threads. Depends only on wrapt-core and pure libraries (ADR-0002).
#![warn(missing_docs)]

pub mod access;
pub mod claims;
pub mod dto;
pub mod events;
pub mod frames;
pub mod preview;
pub mod recordings;

pub use access::{
    ConsoleAccess, ConsoleAccessError, NoConsoleAccess, SandboxRef, SandboxRunState, SandboxState,
    ThreadConsole,
};
pub use claims::{ConsoleClaims, Mode, TicketKind};
pub use events::{PreviewAcl, PreviewOpenedV1, PreviewVisibility};
pub use recordings::{ConsoleError, ConsoleService};

/// The console service name.
pub const SERVICE: &str = "console";
