-- Precomputed values for certified metrics (ADR-0065, ADR-0061).
CREATE TABLE IF NOT EXISTS ${analytics}.metric_daily (metric_key LowCardinality(String), metric_version UInt32, date Date,
    segment_key LowCardinality(String), segment_value String, numerator Float64, denominator Float64, units UInt64,
    computed_at DateTime64(3,'UTC'))
ENGINE = ReplacingMergeTree(computed_at) ORDER BY (metric_key, metric_version, segment_key, segment_value, date);
