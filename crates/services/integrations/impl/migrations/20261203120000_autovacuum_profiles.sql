-- Retention plan D7 (owner R9): autovacuum profile P3 for the integration state tables, whose rows
-- are rewritten on every poll, breaker change or delivery outcome (the updated columns are not
-- indexed). Metadata only: a brief SHARE UPDATE EXCLUSIVE lock, nothing rewritten.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE integrations.sync_cursor SET (
    fillfactor = 80,
    autovacuum_vacuum_scale_factor = 0.02
);

ALTER TABLE integrations.provider_state SET (
    fillfactor = 80,
    autovacuum_vacuum_scale_factor = 0.02
);

ALTER TABLE integrations.webhook_delivery SET (
    fillfactor = 80,
    autovacuum_vacuum_scale_factor = 0.02
);
