-- Experiment exposures (ADR-0061, OR-4): raw, one row per exposure event, filled by a
-- materialized view over analytics.events. Package G owns experiments.exposures_first and
-- everything downstream (ADR-0071). Comes after erased_subjects_dict, which the view calls.
CREATE TABLE IF NOT EXISTS ${analytics}.experiment_exposures
(
    namespace LowCardinality(String), property_id UInt16,
    experiment_key LowCardinality(String), experiment_id UUID, phase UInt16,
    variation_key LowCardinality(String), variation_index UInt8,
    unit_type LowCardinality(String),            -- visitor | user | account
    unit_id String,                              -- bare id (anonymous_id, user_id or account_id); namespace is a column
    person_id UUID,                              -- the event's ingest-time person id; resolved at query time (ADR-0062)
    flag_key LowCardinality(String), hash_version UInt8,
    sdk LowCardinality(String), sdk_version LowCardinality(String), source LowCardinality(String),   -- browser | server | edge
    consent_analytics Enum8('unknown'=0,'granted'=1,'denied'=2,'not_required'=3,'exempt'=4),
    timestamp DateTime64(3,'UTC'), uuid UUID, _inserted_at DateTime64(3,'UTC') DEFAULT now64(3)
) ENGINE = ReplacingMergeTree(_inserted_at)
PARTITION BY toYYYYMM(timestamp)
ORDER BY (experiment_key, phase, unit_type, unit_id, timestamp, uuid)
TTL toDateTime(timestamp) + INTERVAL 25 MONTH DELETE;

CREATE MATERIALIZED VIEW IF NOT EXISTS ${analytics}.experiment_exposures_mv TO ${analytics}.experiment_exposures AS
SELECT namespace, property_id,
       properties.experiment_key::String AS experiment_key, toUUIDOrZero(properties.experiment_id::String) AS experiment_id,
       toUInt16OrZero(properties.phase::String) AS phase,
       properties.variation_key::String AS variation_key, toUInt8OrZero(properties.variation_index::String) AS variation_index,
       properties.unit_type::String AS unit_type, properties.unit_id::String AS unit_id, person_id,
       properties.flag_key::String AS flag_key, toUInt8OrZero(properties.hash_version::String) AS hash_version,
       properties.sdk::String AS sdk, properties.sdk_version::String AS sdk_version, properties.source::String AS source,
       consent_analytics, timestamp, uuid
FROM ${analytics}.events
WHERE event = 'experiment_exposure' AND is_bot = 0 AND consent_analytics NOT IN ('denied', 'exempt')
  AND dictGetOrDefault('${analytics}.erased_subjects_dict', 'erased', tuple(person_id), 0) = 0;
