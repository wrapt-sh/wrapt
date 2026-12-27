-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY calendar_event_ends_at_idx ON meetings.calendar_event (ends_at) WHERE ends_at IS NOT NULL;
