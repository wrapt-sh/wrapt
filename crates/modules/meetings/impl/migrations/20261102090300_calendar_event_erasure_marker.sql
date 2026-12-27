-- calendar_event_erasure_marker: the erasure lock of a cached calendar event, kept on the event
-- itself (CC3a review M3). The lock on `calendar_event_link` goes with the link when a Delete-mode
-- erasure deletes the meeting, and the next sync then wrote the erased attendees, organiser and
-- title back into the cache. The marker is keyed by the event's own identity and outlives the link.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE meetings.calendar_event ADD COLUMN erasure_locked_at timestamptz;
