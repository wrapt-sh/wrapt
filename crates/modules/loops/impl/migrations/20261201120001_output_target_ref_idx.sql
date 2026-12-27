-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY output_target_ref_idx ON loops.output (target_ref) WHERE target_ref IS NOT NULL;
