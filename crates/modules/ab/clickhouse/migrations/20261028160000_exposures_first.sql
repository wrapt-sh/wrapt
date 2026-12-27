-- First exposures per unit (ADR-0071 section 6, DT10 D14): one aggregated row per experiment,
-- phase, unit type, namespace and unit, chained on the raw exposure table of the analytics module.
-- Staging and internal exposures never reach it (DT4a's exposure-context columns, plan review M1):
-- the view carries the filter from the first row, there is no unfiltered interim and no
-- MODIFY QUERY, and the backfill below applies the same filter.
CREATE DATABASE IF NOT EXISTS ${experiments};

CREATE TABLE IF NOT EXISTS ${experiments}.exposures_first
(
    experiment_key LowCardinality(String), phase UInt16,
    unit_type LowCardinality(String), namespace LowCardinality(String), unit_id String,
    first_ts   SimpleAggregateFunction(min, DateTime64(3,'UTC')),
    first_variation AggregateFunction(argMin, String, DateTime64(3,'UTC')),
    variations AggregateFunction(groupUniqArray, String),
    exposures  SimpleAggregateFunction(sum, UInt64)
) ENGINE = AggregatingMergeTree
ORDER BY (experiment_key, phase, unit_type, namespace, unit_id);

CREATE MATERIALIZED VIEW IF NOT EXISTS ${experiments}.exposures_first_mv TO ${experiments}.exposures_first AS
SELECT experiment_key, phase, unit_type, namespace, unit_id,
       min(timestamp) AS first_ts, argMinState(variation_key, timestamp) AS first_variation,
       groupUniqArrayState(variation_key) AS variations, count() AS exposures
FROM ${analytics}.experiment_exposures
WHERE environment = 'production' AND is_internal = 0
GROUP BY experiment_key, phase, unit_type, namespace, unit_id;

-- The backfill of exposures that are already in the raw table, with the same filter. It inserts
-- only while the target is empty, so running the file again never counts an exposure twice.
INSERT INTO ${experiments}.exposures_first
SELECT experiment_key, phase, unit_type, namespace, unit_id,
       min(timestamp) AS first_ts, argMinState(variation_key, timestamp) AS first_variation,
       groupUniqArrayState(variation_key) AS variations, count() AS exposures
FROM ${analytics}.experiment_exposures
WHERE environment = 'production' AND is_internal = 0
  AND (SELECT count() FROM ${experiments}.exposures_first) = 0
GROUP BY experiment_key, phase, unit_type, namespace, unit_id;
