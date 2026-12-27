-- meetings_privacy: the C15 handler, deleting a meeting and the erasure lock (CC3 plan D9, D10,
-- reviews M2, M3, M4).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- A deleted meeting stays as a tombstone: its key, title and date, and who deleted it and why.
-- `deleted_at` exists since the first migration.
ALTER TABLE meetings.meeting
    ADD COLUMN deleted_by uuid,
    ADD COLUMN deletion_reason text;

-- "External participant #n": n is per meeting and stable. `external_key` is a salted SHA-256 of a
-- tombstoned person's address, so a later import of the same address finds the same row without
-- the address being stored (ADR-0019: a tombstoned subject is never recreated).
ALTER TABLE meetings.participant
    -- n counts one meeting's participants, so integer is enough.
    -- squawk-ignore prefer-bigint-over-int
    ADD COLUMN external_n integer,
    ADD COLUMN external_key text;

-- After an erasure request the importer and the calendar ingest withhold later versions.
ALTER TABLE meetings.capture ADD COLUMN erasure_locked_at timestamptz;
ALTER TABLE meetings.calendar_event_link ADD COLUMN erasure_locked_at timestamptz;

-- A withheld version is recorded without content.
ALTER TABLE meetings.capture_event
    ADD CONSTRAINT capture_event_status_v2_check CHECK (status IN
        ('imported', 'failed', 'removed', 'skipped', 'withheld_after_erasure')) NOT VALID;
-- squawk-ignore ban-drop-constraint
ALTER TABLE meetings.capture_event DROP CONSTRAINT capture_event_status_check;
