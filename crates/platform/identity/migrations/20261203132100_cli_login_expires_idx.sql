-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job reads sign-in codes by expiry.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY cli_login_expires_idx ON identity.cli_login (expires_at);
