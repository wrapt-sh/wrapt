//! ClickHouse access for Wrapt (ADR-0060, ADR-0061): configuration, the configured client,
//! the forward-only migration runner with a ledger and test support.
//!
//! One ClickHouse deployment serves several owners (analytics, `dim`, Revenue), so this crate is
//! a platform crate and knows no schema.
//!
//! # JSON columns
//! [`ClickHouse::client`] sets `input_format_binary_read_json_as_string` and
//! `output_format_binary_write_json_as_string`, so a `JSON` column travels as a `String` field of
//! a `#[derive(clickhouse::Row)]` struct (ADR-0060's "JSON as string" insert path). For a table
//! whose `JSON` column has type hints (`analytics.events`) insert through
//! [`ClickHouse::insert_client`], which turns schema validation off (the validated header is
//! refused by the server); the row struct then lists every column without a default, in table
//! order.

pub mod migrate;

mod client;
mod config;
pub mod settle;

#[cfg(feature = "testing")]
pub mod testing;

pub use client::{ClickHouse, ClickHouseError};
pub use config::ClickHouseConfig;
pub use migrate::Databases;
