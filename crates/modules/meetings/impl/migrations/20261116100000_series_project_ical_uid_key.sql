-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- series_project_ical_uid_key: a series is unique per project and iCalendar UID (ADR-0112, PJ8c expand). Beside the global unique, which stays until PJ8c-drop (N-1 and the writers' ON CONFLICT arbiters).
-- No IF NOT EXISTS on a concurrent index: it would hide an invalid index from a failed build.
-- squawk-ignore prefer-robust-stmts
CREATE UNIQUE INDEX CONCURRENTLY series_project_ical_uid_key ON meetings.series (project_id, ical_uid);
