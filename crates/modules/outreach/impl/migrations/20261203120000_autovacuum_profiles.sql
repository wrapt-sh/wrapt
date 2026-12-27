-- Retention plan D7 (owner R9): autovacuum profiles for the outreach tables. `send_request` and
-- `draft` use P5 instead of the plan's P3: their updates set indexed columns (`status`,
-- `created_at`, `proposal_ref`).
-- Metadata only: a brief SHARE UPDATE EXCLUSIVE lock per table, nothing rewritten; fillfactor
-- applies to pages written from now on.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE outreach.processed_event SET (
    autovacuum_vacuum_scale_factor = 0.02,
    autovacuum_vacuum_insert_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.1
);

ALTER TABLE outreach.send_request SET (
    autovacuum_vacuum_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);

ALTER TABLE outreach.draft SET (
    autovacuum_vacuum_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);

