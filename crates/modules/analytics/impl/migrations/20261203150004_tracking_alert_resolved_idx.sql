-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job (analytics.retention_logs) reads resolved alerts oldest first.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY tracking_alert_resolved_idx ON analytics.tracking_alert (resolved_at) WHERE resolved_at IS NOT NULL;
