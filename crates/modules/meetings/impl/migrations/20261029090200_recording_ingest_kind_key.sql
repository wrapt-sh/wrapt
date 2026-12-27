-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The ledger key now includes the kind (CC3 review M7); the next migrations make it the primary key.
-- squawk-ignore prefer-robust-stmts
CREATE UNIQUE INDEX CONCURRENTLY recording_ingest_kind_key ON meetings.recording_ingest (recording_id, generation, kind);
