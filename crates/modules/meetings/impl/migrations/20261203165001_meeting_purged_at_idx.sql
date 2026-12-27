-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY meeting_purged_at_idx ON meetings.meeting (purged_at) WHERE purged_at IS NOT NULL;
