-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY output_proposal_ref_idx ON loops.output (proposal_ref) WHERE proposal_ref IS NOT NULL;
