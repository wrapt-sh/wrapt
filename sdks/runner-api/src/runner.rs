//! What a process runner serves: the provider contract, the guest relay and, optionally, probes.

use crate::{ConformanceProbes, GuestLink, provider::SandboxProvider};

pub trait Runner: SandboxProvider + GuestLink {
    /// The conformance probes, if this runner offers them.
    fn probes(&self) -> Option<&dyn ConformanceProbes> {
        None
    }
}
