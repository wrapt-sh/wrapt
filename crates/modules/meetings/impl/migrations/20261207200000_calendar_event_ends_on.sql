-- The last day of an all-day event (Google's exclusive end date minus one day) and the `updated`
-- version it was derived from. Both nullable, no default: a metadata-only change. The sweeper
-- rule `meetings.calendar_event` deletes an unlinked all-day row only while `ends_on_of` still
-- equals `updated`, so a row the previous binary rewrote is not deleted on a stale date.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE meetings.calendar_event
    ADD COLUMN ends_on date,
    ADD COLUMN ends_on_of timestamptz;
