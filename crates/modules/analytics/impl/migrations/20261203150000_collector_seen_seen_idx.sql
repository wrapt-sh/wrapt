-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job (analytics.retention_logs) reads collector instances oldest first.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY collector_seen_seen_idx ON analytics.collector_seen (seen_at);
