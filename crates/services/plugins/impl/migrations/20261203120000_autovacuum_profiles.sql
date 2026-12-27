-- Retention plan D7 (owner R9): autovacuum profiles for the plugin service tables. Metadata only:
-- each ALTER TABLE takes a brief SHARE UPDATE EXCLUSIVE lock and rewrites nothing; fillfactor
-- applies to pages written from now on.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- P1: one row per service plugin, upserted on every health check (the updated columns are not
-- indexed).
ALTER TABLE plugins.service_health SET (
    fillfactor = 50,
    autovacuum_vacuum_scale_factor = 0,
    autovacuum_vacuum_threshold = 50,
    autovacuum_analyze_scale_factor = 0.5
);

-- P5 instead of the plan's P3: every delivery attempt sets `next_attempt_at` and `settled_at`,
-- which the partial indexes `webhook_delivery_due_idx` and `webhook_delivery_settled_idx` cover, so
-- HOT is blocked; the plan's own rule gives P5.
ALTER TABLE plugins.webhook_delivery SET (
    autovacuum_vacuum_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);
