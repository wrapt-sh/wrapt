-- PF-28: earlier autovacuum on the outbox default partition and the dedupe ledger (scale factor
-- 0.02, the default is 0.2). Storage options cannot be set on a partitioned parent; the weekly
-- partitions created later by the maintenance job use the default. Metadata only (SHARE UPDATE
-- EXCLUSIVE).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE events.processed_event SET (autovacuum_vacuum_scale_factor = 0.02);
ALTER TABLE events.outbox_default SET (autovacuum_vacuum_scale_factor = 0.02);
