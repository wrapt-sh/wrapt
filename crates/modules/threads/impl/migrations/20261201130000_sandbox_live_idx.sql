-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY sandbox_live_idx ON threads.sandbox (thread_id) WHERE state NOT IN ('suspended_hot', 'suspended_cold', 'terminated', 'failed') OR desired_state = 'running';
