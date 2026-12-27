//! Test support. The fake provider and the conformance suite live in `wrapt-runner-sdk`
//! (ADR-0117) and stay reachable at these paths; the Docker and Kubernetes fakes stay here.

pub mod fake_docker;
pub mod fake_kube;

pub use wrapt_runner_sdk::{FakeConfig, FakeGuest, FakeProvider, FakeState};
pub use wrapt_runner_sdk::{contract, fake};
