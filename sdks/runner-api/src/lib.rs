//! `wrapt-runner-api`: the runner contract (ADR-0117). The `SandboxProvider` trait, its
//! types and errors, `Capabilities`, the guest relay (`GuestLink`, `GuestSession`), the
//! `runner.v1` wire types and the `Runner` and `ConformanceProbes` traits. Apache-2.0: what
//! others build runners on (ADR-0114).

pub mod guest_link;
pub mod probes;
pub mod protocol;
pub mod provider;
pub mod runner;

pub use guest_link::{GuestLink, GuestSession, MAX_LINE_BYTES};
pub use probes::{ConformanceProbes, FileTree};
pub use runner::Runner;
