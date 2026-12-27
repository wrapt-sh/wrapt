-- Per-source settings that the dbt models used to hardcode (ADR-0073 section 2, ADR-0075 section 1,
-- DT7b plan D5), as versioned tables plus dictionaries. Also the dictionary-source user: a
-- passwordless user that can log in only from the server itself and holds SELECT on the source
-- tables, so no credentials appear in DDL (the DT2 pattern).
CREATE USER IF NOT EXISTS harness_revenue_dict IDENTIFIED WITH no_password HOST LOCAL;

-- One row per source; a newer `version` replaces the row, `is_deleted = 1` removes it.
CREATE TABLE IF NOT EXISTS ${revenue_dict}.seat_settings
(
    source_id String,
    seat_metadata_key String DEFAULT 'product_name',
    unlimited_free_threshold UInt64 DEFAULT 10000,
    version UInt64,
    is_deleted UInt8 DEFAULT 0,
    updated_at DateTime64(3, 'UTC') DEFAULT now64(3)
)
ENGINE = ReplacingMergeTree(version, is_deleted)
ORDER BY source_id;

-- Manual per-price classification overrides, one row per (source, price).
CREATE TABLE IF NOT EXISTS ${revenue_dict}.price_overrides
(
    source_id String,
    price_id String,
    override_category String DEFAULT '',
    override_kind String DEFAULT '',
    override_unlimited Int8 DEFAULT -1,        -- -1: no override
    version UInt64,
    is_deleted UInt8 DEFAULT 0,
    updated_at DateTime64(3, 'UTC') DEFAULT now64(3)
)
ENGINE = ReplacingMergeTree(version, is_deleted)
ORDER BY (source_id, price_id);

GRANT SELECT ON ${revenue_dict}.seat_settings TO harness_revenue_dict;
GRANT SELECT ON ${revenue_dict}.price_overrides TO harness_revenue_dict;

-- Dictionaries over the current (FINAL, not deleted) rows; the models call dictGetOrDefault with
-- the documented defaults for a source without a row.
CREATE DICTIONARY IF NOT EXISTS ${revenue_dict}.seat_settings_dict
(
    source_id String,
    seat_metadata_key String DEFAULT 'product_name',
    unlimited_free_threshold UInt64 DEFAULT 10000
)
PRIMARY KEY source_id
SOURCE(CLICKHOUSE(QUERY 'SELECT source_id, seat_metadata_key, unlimited_free_threshold FROM ${revenue_dict}.seat_settings FINAL WHERE is_deleted = 0' USER 'harness_revenue_dict'))
LAYOUT(COMPLEX_KEY_HASHED())
LIFETIME(MIN 60 MAX 120);

CREATE DICTIONARY IF NOT EXISTS ${revenue_dict}.price_overrides_dict
(
    source_id String,
    price_id String,
    override_category String DEFAULT '',
    override_kind String DEFAULT '',
    override_unlimited Int8 DEFAULT -1
)
PRIMARY KEY source_id, price_id
SOURCE(CLICKHOUSE(QUERY 'SELECT source_id, price_id, override_category, override_kind, override_unlimited FROM ${revenue_dict}.price_overrides FINAL WHERE is_deleted = 0' USER 'harness_revenue_dict'))
LAYOUT(COMPLEX_KEY_HASHED())
LIFETIME(MIN 60 MAX 120);
