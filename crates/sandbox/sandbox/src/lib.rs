//! `wrapt-sandbox`: the sandbox control plane (ADR-0050), its `local` provider for the
//! development threads VM (ADR-0092) and its `k8s` provider for thread pods in production
//! (ADR-0050 amendment of 2026-10-30).

pub mod cli;
pub mod control;
pub mod fence;
pub mod guest_link;
pub mod home;
pub mod host;
pub mod host_key;
pub mod k8s;
pub mod local;
pub mod provider;
pub mod runner;
pub mod runner_agent;

pub use guest_link::{GuestLink, GuestSession};
#[cfg(any(test, feature = "testing"))]
pub use wrapt_runner_sdk::provider_contract_tests;

#[cfg(any(test, feature = "testing"))]
pub mod testing;
