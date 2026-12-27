-- media_packaging: HLS packaging of stored recordings (CC3 plan D4, review M1, M2, M7).
-- `recording` gains the package state and what Files returned; the ingest ledger gains a kind so
-- a package is as durable an obligation as a raw ingest; the meeting gains the owed revocation of
-- issued playback grants.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE meetings.recording
    ADD COLUMN package_state text NOT NULL DEFAULT 'none',
    ADD COLUMN package_file_id uuid,
    ADD COLUMN package_prefix text,
    -- A package format version and a retry count stay small, so integer is enough.
    -- squawk-ignore prefer-bigint-over-int
    ADD COLUMN package_version integer,
    ADD COLUMN probe jsonb,
    ADD COLUMN packaged_at timestamptz,
    -- squawk-ignore prefer-bigint-over-int
    ADD COLUMN package_attempts integer NOT NULL DEFAULT 0,
    ADD COLUMN package_error text,
    -- The raw original is deleted once the package is ready and this time has passed.
    ADD COLUMN raw_purge_due_at timestamptz,
    ADD COLUMN raw_purge_next_at timestamptz,
    ADD COLUMN raw_purged_at timestamptz,
    -- A Files purge of the bundle, owed after commit (as purge_due_at is for the raw file).
    ADD COLUMN package_purge_due_at timestamptz,
    ADD COLUMN package_purge_next_at timestamptz;

ALTER TABLE meetings.recording
    ADD CONSTRAINT recording_package_state_check CHECK (package_state IN
        ('none', 'pending', 'processing', 'ready', 'failed', 'waiting_toolchain')) NOT VALID;

ALTER TABLE meetings.recording_ingest
    ADD COLUMN kind text NOT NULL DEFAULT 'raw',
    ADD COLUMN package_ref text;

ALTER TABLE meetings.recording_ingest
    ADD CONSTRAINT recording_ingest_kind_check CHECK (kind IN ('raw', 'package')) NOT VALID;

-- Playback grants of this meeting's bundles must be revoked at or after this time (plan D2).
ALTER TABLE meetings.meeting
    ADD COLUMN media_revoke_due_at timestamptz;
