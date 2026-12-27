//! Wrapt telemetry: `tracing` subscriber setup (pretty or JSON logs, filter from config).
//!
//! OTLP export, sampling and metrics helpers are ADR-0017 follow-ups and are not part of this crate yet.

mod config;
mod json;
mod setup;

pub use config::{LogFormat, TelemetryConfig, TelemetryError};
pub use setup::{CONTENT_BEARING_TARGETS, SILENT_TARGETS, init, layer};

#[cfg(test)]
mod tests;
