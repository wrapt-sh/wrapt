-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- Pages of a trash batch, for the trash list count (performance plan PF-16).
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY note_trash_batch_idx ON notes.note (trash_batch) WHERE trash_batch IS NOT NULL;
