-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The retention job (files.retention_logs) reads finished ingest attempts oldest first.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY ingest_attempt_done_idx ON files.ingest_attempt (updated_at)
    WHERE state IN ('published', 'aborted');
