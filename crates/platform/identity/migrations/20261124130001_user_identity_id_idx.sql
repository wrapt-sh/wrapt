-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
CREATE UNIQUE INDEX CONCURRENTLY user_identity_id_idx ON identity.user_identity (id);
