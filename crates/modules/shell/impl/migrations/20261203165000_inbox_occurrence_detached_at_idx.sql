-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY inbox_occurrence_detached_at_idx ON shell.inbox_occurrence (at) WHERE item_id IS NULL;
