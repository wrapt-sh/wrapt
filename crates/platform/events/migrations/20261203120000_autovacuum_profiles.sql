-- Retention plan D7 (owner R9): autovacuum profile P4 for the dedupe ledger and the outbox.
-- Metadata only: each ALTER TABLE takes a brief SHARE UPDATE EXCLUSIVE lock and rewrites nothing;
-- fillfactor applies to pages written from now on. A partitioned parent cannot carry storage
-- options: the default partition carries them here, the weekly creation code (`partitions.rs`)
-- sets them on every new partition, and the partitions job tunes the weekly partitions that
-- already exist (a DO block is not allowed in a migration). The outbox publisher updates each row
-- once, hence fillfactor 80.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE events.processed_event SET (
    autovacuum_vacuum_scale_factor = 0.02,
    autovacuum_vacuum_insert_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.1
);

ALTER TABLE events.outbox_default SET (
    fillfactor = 80,
    autovacuum_vacuum_scale_factor = 0.02,
    autovacuum_vacuum_insert_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);
