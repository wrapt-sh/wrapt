-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job (crm.retention_logs) reads guard rows oldest first.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY feed_event_applied_idx ON crm.feed_event (applied_at);
