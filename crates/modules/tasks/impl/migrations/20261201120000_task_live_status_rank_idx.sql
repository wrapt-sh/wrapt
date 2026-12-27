-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY task_live_status_rank_idx ON tasks.task (status, rank) WHERE archived_at IS NULL AND deleted_at IS NULL;
