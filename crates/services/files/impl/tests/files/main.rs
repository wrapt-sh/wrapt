//! wrapt-files integration tests: files. Each module is a former test binary.

#[allow(clippy::print_stderr)]
#[path = "../support/mod.rs"]
mod support;

mod api;
mod authz;
mod ingest;
mod jobs;
mod matrix;
mod media_ffmpeg;
mod media_origin;
mod media_package;
mod privacy;
mod purge_prefix;
mod retention_logs;
mod schema;
mod service;
mod service_races;
mod service_reads;
mod sniff;
mod store_contract;
mod store_local;
mod store_local_blob;
mod store_local_review;
mod store_memory;
mod store_s3;
