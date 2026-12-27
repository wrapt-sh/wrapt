-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job (analytics.retention_logs) reads loaded missing parts oldest first.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY archive_missing_found_idx ON analytics.archive_missing (found_at) WHERE loaded_at IS NOT NULL;
