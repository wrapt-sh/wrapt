-- The analytics retention for first exposures (PRD-08 section 11, ADR-0019, plan D26): a unit's
-- row is deleted 25 months after its first exposure, as the raw exposure table's rows are
-- (`analytics.experiment_exposures`, ADR-0061). The privacy entry of the `ab` module names this
-- clause as the enforcement of `ab.exposures_first`.
ALTER TABLE ${experiments}.exposures_first
    MODIFY TTL toDateTime(first_ts) + INTERVAL 25 MONTH DELETE;
