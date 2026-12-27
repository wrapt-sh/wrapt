-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job (analytics.retention_logs) reads closed pods oldest first.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY archive_pod_closed_idx ON analytics.archive_pod (closed_at);
