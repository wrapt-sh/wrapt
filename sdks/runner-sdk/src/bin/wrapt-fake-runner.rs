//! The reference runner: serves the in-memory `FakeProvider` over `runner.v1` on stdio. It is
//! the self-test target for `wrapt runner conformance` and the template for a Rust runner.

use std::sync::Arc;

use wrapt_runner_sdk::{FakeProvider, FakeState, serve::serve_stdio};

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    // Every instance shares one backend, like a real runner restarted on the same resources.
    let state = Arc::new(FakeState::default());
    let factory = move |_: &_| Ok(FakeProvider::with_state(Arc::clone(&state)));
    match serve_stdio(factory).await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(_) => std::process::ExitCode::FAILURE,
    }
}
