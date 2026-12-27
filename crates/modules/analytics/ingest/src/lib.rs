//! The ingestion library shared by the edge (`wrapt-collect`) and the module implementation
//! (`wrapt-analytics`), ADR-0060.
//!
//! Pure code, no IO and no async runtime:
//!
//! * [`rows`]: the ClickHouse row structs, one per table the edge writes;
//! * [`archive`]: the archive's tagged NDJSON + zstd codec and its key layout;
//! * [`manifest`]: the per-minute manifest and the `closed` marker;
//! * [`ids`]: person-ID derivation (a one-way door, golden vectors pin it);
//! * [`insert`]: the pinned ClickHouse insert settings and the deduplication token;
//! * [`pii`]: the personal-data detectors and the URL query deny list (ADR-0068).
#![warn(missing_docs)]

pub mod archive;
pub mod ids;
pub mod insert;
pub mod manifest;
pub mod pii;
pub mod rows;
