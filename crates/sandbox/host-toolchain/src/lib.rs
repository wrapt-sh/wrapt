//! The host toolchain lookup and the as-user executor it runs tools through (OS4d, ADR-0117
//! section 4).
//!
//! Split out of `wrapt-sandbox` so that a crate that only needs to find and verify the
//! toolchain bundle (the server's managed local runner) does not link the Docker, Kubernetes
//! and HTTP stack of the sandbox control plane. `wrapt-sandbox` re-exports both modules at their
//! old paths, `wrapt_sandbox::host::{asuser, toolchain}`. Standard library only.

pub mod asuser;
pub mod toolchain;
