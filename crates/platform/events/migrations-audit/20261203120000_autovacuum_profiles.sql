-- Retention plan D7 (owner R9): autovacuum profile P4 for the audit tables. Rows are inserted once
-- and never updated, so fillfactor 90 only leaves a little room; the insert and analyze factors let
-- autovacuum set visibility and statistics on tables that never see an update. Metadata only.
-- A partitioned parent cannot carry storage options: the default partitions carry them here, the
-- monthly creation code (`partitions.rs`) sets them on every new partition, and the partitions job
-- tunes the monthly partitions that already exist (a DO block is not allowed in a migration).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE audit.processed_event SET (
    autovacuum_vacuum_scale_factor = 0.02,
    autovacuum_vacuum_insert_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.1
);

ALTER TABLE audit.entry_default SET (
    fillfactor = 90,
    autovacuum_vacuum_scale_factor = 0.02,
    autovacuum_vacuum_insert_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);

ALTER TABLE audit.agent_call_default SET (
    fillfactor = 90,
    autovacuum_vacuum_scale_factor = 0.02,
    autovacuum_vacuum_insert_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);
