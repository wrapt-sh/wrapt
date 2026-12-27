-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job (events.retention_logs) reads resolved dead letters oldest first.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY dead_letter_resolved_idx ON events.dead_letter (resolved_at) WHERE resolved_at IS NOT NULL;
