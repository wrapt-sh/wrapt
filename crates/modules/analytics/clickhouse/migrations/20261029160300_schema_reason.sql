-- The reason of a `violation` (PA-FR-09, ADR-0061 "As built (DT6b)"): the edge stamps
-- `schema_status = violation` when an event breaks its registry entry and records which rule
-- and which property here, as `<rule>:<property>` (`type_mismatch:plan`). Empty for planned and
-- unplanned events and for every row written before the registry existed.
ALTER TABLE ${analytics}.events
    ADD COLUMN IF NOT EXISTS schema_reason LowCardinality(String) DEFAULT '' AFTER schema_status;
