-- Retention plan D7 (owner R9): autovacuum profiles for the AI tables. Metadata only: each ALTER
-- TABLE takes a brief SHARE UPDATE EXCLUSIVE lock and rewrites nothing; fillfactor applies to pages
-- written from now on.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- P3 with fillfactor 85: a call row is inserted, then updated once or twice when the call
-- finishes (none of the updated columns is indexed).
ALTER TABLE ai.call SET (
    fillfactor = 85,
    autovacuum_vacuum_scale_factor = 0.02
);

-- P1: one row per provider and model, upserted on every response header.
ALTER TABLE ai.rate_gate SET (
    fillfactor = 50,
    autovacuum_vacuum_scale_factor = 0,
    autovacuum_vacuum_threshold = 50,
    autovacuum_analyze_scale_factor = 0.5
);
