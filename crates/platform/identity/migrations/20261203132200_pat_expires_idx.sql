-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job reads ended personal access tokens by expiry.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY pat_expires_idx ON identity.pat (expires_at);
