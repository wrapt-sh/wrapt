-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job (threads.retention_logs) reads released leases oldest first.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY pool_lease_released_idx ON threads.pool_lease (released_at) WHERE state = 'released';
