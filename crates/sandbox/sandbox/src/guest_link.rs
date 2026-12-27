//! The guest relay. `GuestLink` and `GuestSession` live in `wrapt-runner-api` (ADR-0117);
//! this module keeps their old paths and adapts Docker exec streams to them.

pub use wrapt_runner_api::guest_link::*;

use crate::local::docker::ExecStream;

/// Frames a Docker exec stream as a relay session (the `GuestSession::from_exec` of old).
pub(crate) fn session_from_exec(exec: ExecStream) -> GuestSession {
    GuestSession::from_streams(exec.stdout, exec.stdin)
}
