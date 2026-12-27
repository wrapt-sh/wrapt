-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- Raw originals due for deletion after packaging (CC3 D4).
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY recording_raw_purge_idx ON meetings.recording (raw_purge_due_at) WHERE raw_purge_due_at IS NOT NULL AND raw_purged_at IS NULL;
