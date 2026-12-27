//! wrapt-realtime integration tests: realtime. Each module is a former test binary.

#[path = "../support/mod.rs"]
mod support;

mod authorize;
mod broadcast;
mod connection;
mod drain;
mod notify;
mod replay;
mod streams;
mod system;
mod tailer;
mod ws_auth;
mod ws_backpressure;
mod ws_classes;
mod ws_notify;
mod ws_permissions;
mod ws_projects;
mod ws_protocol;
mod ws_reconcile;
mod ws_resume;
