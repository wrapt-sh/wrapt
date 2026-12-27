-- Retention plan D7 (owner R9): autovacuum profile P3 for the console tunnels and previews, whose
-- rows are rewritten on every heartbeat or access (the updated columns are not indexed). Metadata
-- only: a brief SHARE UPDATE EXCLUSIVE lock, nothing rewritten.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE console.tunnel SET (
    fillfactor = 80,
    autovacuum_vacuum_scale_factor = 0.02
);

ALTER TABLE console.preview SET (
    fillfactor = 80,
    autovacuum_vacuum_scale_factor = 0.02
);
