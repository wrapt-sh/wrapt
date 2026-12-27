-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job reads signals by received_at.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY workflow_signal_received_idx ON jobs.workflow_signal (received_at);
