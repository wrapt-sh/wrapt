-- Exposure context (plan DT4 D13, review M2): the raw exposure table keeps staging and internal
-- exposures (its view drops only bots, denied/exempt consent and erased subjects), so the query
-- layer must be able to drop them itself, before it aggregates first exposures and crossovers.
-- The two columns come from the event row (ADR-0061 `environment`, `is_internal`). Existing rows
-- read the type defaults: an empty environment and 0; they predate any caller of this context.
ALTER TABLE ${analytics}.experiment_exposures
    ADD COLUMN IF NOT EXISTS environment LowCardinality(String),
    ADD COLUMN IF NOT EXISTS is_internal UInt8;

ALTER TABLE ${analytics}.experiment_exposures_mv MODIFY QUERY
SELECT namespace, property_id,
       properties.experiment_key::String AS experiment_key, toUUIDOrZero(properties.experiment_id::String) AS experiment_id,
       toUInt16OrZero(properties.phase::String) AS phase,
       properties.variation_key::String AS variation_key, toUInt8OrZero(properties.variation_index::String) AS variation_index,
       properties.unit_type::String AS unit_type, properties.unit_id::String AS unit_id, person_id,
       properties.flag_key::String AS flag_key, toUInt8OrZero(properties.hash_version::String) AS hash_version,
       properties.sdk::String AS sdk, properties.sdk_version::String AS sdk_version, properties.source::String AS source,
       consent_analytics, timestamp, uuid, environment, is_internal
FROM ${analytics}.events
WHERE event = 'experiment_exposure' AND is_bot = 0 AND consent_analytics NOT IN ('denied', 'exempt')
  AND dictGetOrDefault('${analytics}.erased_subjects_dict', 'erased', tuple(person_id), 0) = 0;
