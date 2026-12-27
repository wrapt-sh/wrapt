-- Retention plan D7 (owner R9): autovacuum profile P3 for the child counters (one UPDATE per child
-- created; `next` is not part of the primary key, so the updates are HOT). Metadata only: a brief
-- SHARE UPDATE EXCLUSIVE lock, nothing rewritten.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE graph.child_counter SET (
    fillfactor = 80,
    autovacuum_vacuum_scale_factor = 0.02
);
