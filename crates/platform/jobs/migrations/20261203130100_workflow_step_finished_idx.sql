-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job reads steps by finished_at.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY workflow_step_finished_idx ON jobs.workflow_step (finished_at);
