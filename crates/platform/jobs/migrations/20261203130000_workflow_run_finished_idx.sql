-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job (jobs.retention_logs) reads finished runs oldest first.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY workflow_run_finished_idx ON jobs.workflow_run (finished_at) WHERE finished_at IS NOT NULL;
