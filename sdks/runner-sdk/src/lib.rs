//! `wrapt-runner-sdk`: what a runner author builds and tests with (ADR-0117). The in-memory
//! reference provider, the conformance suite every runner must pass, the `runner.v1` stdio
//! server (`serve`), the host client that drives a runner process (`host`) and the contract
//! wrapt for a process (`process_wrapt`). A runner may skip a case only when its
//! `Capabilities` declare the feature absent. Apache-2.0 (ADR-0114).

pub mod contract;
pub mod fake;
mod framing;
pub mod host;
pub mod process_wrapt;
pub mod serve;
pub mod suite;

pub use fake::{FakeConfig, FakeGuest, FakeProvider, FakeState};
pub use wrapt_runner_api::provider;
