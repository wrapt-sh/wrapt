-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- A Zoom host answer applies to every cached copy of the conference (CC3 D7).
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY calendar_event_conference_idx ON meetings.calendar_event (conference_key) WHERE conference_key IS NOT NULL;
