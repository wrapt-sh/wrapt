//! The pinned ClickHouse insert settings (plan DT3 D5) and the deduplication token.
//!
//! Pinned against ClickHouse 26.8.36. `SELECT name, value FROM system.settings WHERE name ILIKE
//! '%dedup%'` there lists, among others, `insert_deduplicate` (1), `async_insert_deduplicate`
//! (**0**), `deduplicate_blocks_in_dependent_materialized_views` (1),
//! `update_insert_deduplication_token_in_dependent_materialized_views` (**0**) and
//! `insert_deduplication_token` (empty). Asynchronous inserts do **not** deduplicate unless
//! `async_insert_deduplicate = 1`, and a user-supplied token must be refreshed per dependent
//! materialized view (`update_insert_deduplication_token_in_dependent_materialized_views = 1`),
//! otherwise the views' target tables (`ingest_batches`, `experiment_exposures`) would treat
//! the retry of one batch differently from the base table. The server's defaults for
//! `async_insert` and `wait_for_async_insert` are also 1 on this version; they are pinned here so
//! a configuration change cannot turn them off.
//!
//! The token only helps on replicated tables (`replicated_deduplication_window*`). On the
//! non-replicated `MergeTree` of development and CI `non_replicated_deduplication_window` is 0
//! and the token has no effect, which is why every assertion counts with `LIMIT 1 BY uuid`
//! (ADR-0061 rule 1).

use uuid::Uuid;

/// The settings of every insert of the edge and the reconciler, as `(name, value)`.
pub const INSERT_SETTINGS: &[(&str, &str)] = &[
    ("async_insert", "1"),
    ("wait_for_async_insert", "1"),
    ("async_insert_busy_timeout_max_ms", "1000"),
    ("async_insert_deduplicate", "1"),
    ("insert_deduplicate", "1"),
    ("deduplicate_blocks_in_dependent_materialized_views", "1"),
    (
        "update_insert_deduplication_token_in_dependent_materialized_views",
        "1",
    ),
    // `wrapt_clickhouse::ClickHouse::client` already sets this; repeated so a bare client works.
    ("input_format_binary_read_json_as_string", "1"),
];

/// The setting that carries the deduplication token.
pub const TOKEN_SETTING: &str = "insert_deduplication_token";

/// The deduplication token of a batch's insert: `<batch_id>` for the event table or
/// `<batch_id>:<part>` for a side table or a repair (`consent`, `pii`, `events`).
#[must_use]
pub fn token(batch_id: Uuid, part: Option<&str>) -> String {
    match part {
        Some(part) => format!("{}:{part}", batch_id.hyphenated()),
        None => batch_id.hyphenated().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_is_the_batch_id_with_an_optional_part() {
        let id = Uuid::from_u128(0x0190_a5c0_0000_7000_8000_0000_0000_0001);
        assert_eq!(token(id, None), "0190a5c0-0000-7000-8000-000000000001");
        assert_eq!(
            token(id, Some("consent")),
            "0190a5c0-0000-7000-8000-000000000001:consent"
        );
    }

    #[test]
    fn the_async_insert_settings_are_pinned() {
        let get = |name: &str| {
            INSERT_SETTINGS
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| *v)
        };
        assert_eq!(get("async_insert"), Some("1"));
        assert_eq!(get("wait_for_async_insert"), Some("1"));
        assert_eq!(get("async_insert_busy_timeout_max_ms"), Some("1000"));
        assert_eq!(get("async_insert_deduplicate"), Some("1"));
        assert_eq!(get("input_format_binary_read_json_as_string"), Some("1"));
    }
}
