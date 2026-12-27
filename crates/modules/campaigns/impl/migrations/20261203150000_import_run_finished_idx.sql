-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job (campaigns.retention_logs) reads finished import runs oldest first.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY import_run_finished_idx ON campaigns.import_run (finished_at) WHERE finished_at IS NOT NULL;
