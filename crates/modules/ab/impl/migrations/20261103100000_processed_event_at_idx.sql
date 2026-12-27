-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The purge of the dedupe ledger reads it by processed_at (performance plan PF-25).
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY processed_event_at_idx ON experiments.processed_event (processed_at);
