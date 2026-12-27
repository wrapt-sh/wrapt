-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The speaker foreign key lookup when speakers are purged (performance plan PF-24).
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY transcript_segment_speaker_idx ON meetings.transcript_segment (speaker_id) WHERE speaker_id IS NOT NULL;
