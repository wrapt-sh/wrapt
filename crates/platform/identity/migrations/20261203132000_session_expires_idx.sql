-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job (identity.retention_logs) reads ended sessions oldest first.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY session_expires_idx ON identity.session (expires_at);
