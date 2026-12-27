-- Retention plan D7 (owner R9): autovacuum profiles for the tasks tables. `code_link` uses P5
-- instead of the plan's P3: the webhook upsert rewrites `branch` and soft removal sets
-- `removed_at`, both in partial indexes, so HOT is blocked.
-- Metadata only: a brief SHARE UPDATE EXCLUSIVE lock per table, nothing rewritten; fillfactor
-- applies to pages written from now on.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE tasks.tool_request SET (
    fillfactor = 70,
    autovacuum_vacuum_scale_factor = 0.01,
    autovacuum_vacuum_threshold = 100
);

ALTER TABLE tasks.code_link SET (
    autovacuum_vacuum_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);

ALTER TABLE tasks.processed_event SET (
    autovacuum_vacuum_scale_factor = 0.02,
    autovacuum_vacuum_insert_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.1
);
