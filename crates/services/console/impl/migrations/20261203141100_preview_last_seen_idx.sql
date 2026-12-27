-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job (console.retention_logs) reads previews by last report, oldest first.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY preview_last_seen_idx ON console.preview (last_seen_at);
