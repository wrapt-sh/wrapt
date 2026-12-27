-- recording_ingest: the durable record of every Files ingest a recording fetch starts (CC1b
-- review M1-M4). The row keeps the owner and the ingest reference the fetch used, so a retry
-- after a merge still finds the file under its original owner, a stale generation's file can be
-- purged, and an unlinked file stays owed to cleanup until Files answers. It holds ids only.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE meetings.recording_ingest (
    recording_id uuid NOT NULL REFERENCES meetings.recording (id) ON DELETE CASCADE,
    generation bigint NOT NULL,
    -- The meeting the first ingest of this generation was owned by (it can merge away later).
    owner_meeting_id uuid NOT NULL,
    owner_ref text NOT NULL,
    ingest_ref text NOT NULL,
    -- open: the file may exist and is not linked; linked: a recording row holds it;
    -- cleaned: nothing is left in Files.
    state text NOT NULL CHECK (state IN ('open', 'linked', 'cleaned')),
    file_id uuid,
    next_check_at timestamptz NOT NULL,
    legal_hold boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    PRIMARY KEY (recording_id, generation)
);

CREATE INDEX recording_ingest_open_idx ON meetings.recording_ingest (state, next_check_at)
    WHERE state = 'open';

-- The next time a Files purge that answered "held" is tried again.
ALTER TABLE meetings.recording
    ADD COLUMN purge_next_at timestamptz;
