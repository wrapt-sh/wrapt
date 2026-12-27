-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- The language filter of the calls list (CC3 plan D13).
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY meeting_languages_idx ON meetings.meeting USING gin (languages) WHERE languages IS NOT NULL;
