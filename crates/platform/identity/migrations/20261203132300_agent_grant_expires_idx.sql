-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job reads ended agent grants by expiry.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY agent_grant_expires_idx ON identity.agent_grant (expires_at);
