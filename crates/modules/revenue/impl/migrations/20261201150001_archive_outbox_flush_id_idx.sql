-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY archive_outbox_flush_id_idx ON revenue.archive_outbox (flush_id, flush_key) WHERE flush_id IS NOT NULL;
