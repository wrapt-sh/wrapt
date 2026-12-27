//! wrapt-ai-api integration tests: ai_api. Each module is a former test binary.

#[allow(clippy::unwrap_used)]
#[path = "../common/mod.rs"]
mod common;

mod contracts;
mod prompts;
mod serde;
mod testing;
