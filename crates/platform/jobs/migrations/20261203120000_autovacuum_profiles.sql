-- Retention plan D7 (owner R9): autovacuum profiles for the job tables. Metadata only: each ALTER
-- TABLE takes a brief SHARE UPDATE EXCLUSIVE lock and rewrites nothing; fillfactor applies to pages
-- written from now on.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- P4: jobs.job keeps its fillfactor 70 and scale 0.01 and gains the analyze and insert factors.
ALTER TABLE jobs.job SET (
    autovacuum_analyze_scale_factor = 0.02,
    autovacuum_vacuum_insert_scale_factor = 0.02
);

-- P1: a few dozen leases, each heartbeat-updated every few seconds (the updated columns are not
-- indexed, so the updates are HOT).
ALTER TABLE jobs.singleton SET (
    fillfactor = 50,
    autovacuum_vacuum_scale_factor = 0,
    autovacuum_vacuum_threshold = 50,
    autovacuum_analyze_scale_factor = 0.5
);

-- P5 instead of the plan's P1: every update of these two sets an indexed column (`updated_at` of
-- rate_bucket_updated_idx, `next_run_at` of schedule_due_idx), so HOT is blocked and a low
-- fillfactor would only waste space.
ALTER TABLE jobs.rate_bucket SET (
    autovacuum_vacuum_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);

ALTER TABLE jobs.schedule SET (
    autovacuum_vacuum_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);
