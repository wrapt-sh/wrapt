-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- Bundle purges owed after commit (CC3 D4).
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY recording_package_purge_idx ON meetings.recording (package_purge_due_at) WHERE package_purge_due_at IS NOT NULL;
