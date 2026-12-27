-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- Meetings whose issued playback grants are still to be revoked (CC3 D2, review M1).
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY meeting_media_revoke_idx ON meetings.meeting (media_revoke_due_at) WHERE media_revoke_due_at IS NOT NULL;
