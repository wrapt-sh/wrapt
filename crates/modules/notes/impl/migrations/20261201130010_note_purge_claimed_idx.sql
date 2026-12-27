-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY note_purge_claimed_idx ON notes.note (purge_claimed_at) WHERE purge_claimed_at IS NOT NULL;
