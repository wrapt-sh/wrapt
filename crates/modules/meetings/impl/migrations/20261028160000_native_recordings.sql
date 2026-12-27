-- native_recordings: Meet and Zoom cloud recordings as rows of their own (CC1b plan D1, D4b,
-- D8; ADR-0047 section 1.3, ADR-0041). A recording is not a capture: a capture is Granola
-- content and drives the ACL class, search and retention, and a video must not make a meeting
-- organisation-visible or searchable. `recording` holds each recording part and where its
-- original is stored; `recording_source` holds who can read it.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE meetings.recording (
    id uuid PRIMARY KEY,
    meeting_id uuid REFERENCES meetings.meeting (id),
    provider text NOT NULL CHECK (provider IN ('meet_native', 'zoom_cloud')),
    -- Meet: conferenceRecords/<c>/recordings/<r>; Zoom: <meeting uuid>/<file id>.
    provider_ref text NOT NULL,
    -- meet:<code> | zoom:<meeting number>
    conference_key text NOT NULL,
    conference_started_at timestamptz,
    conference_ended_at timestamptz,
    started_at timestamptz NOT NULL,
    ended_at timestamptz NOT NULL,
    -- Drive file id | Zoom file id.
    provider_file_id text NOT NULL,
    recording_type text,
    declared_size bigint,
    duration_ms bigint,
    status text NOT NULL CHECK (status IN
        ('discovered', 'unmatched', 'fetching', 'stored', 'skipped', 'failed', 'purged')),
    skip_reason text,
    failure_reason text,
    attempts bigint NOT NULL DEFAULT 0,
    -- Bumped when a reversible purge is undone: every generation is a new Files ingest identity.
    generation bigint NOT NULL DEFAULT 1,
    -- files.object id once stored (no foreign key across schemas).
    file_id uuid,
    size_bytes bigint,
    sha256 bytea,
    stored_at timestamptz,
    consent_recorded_at timestamptz,
    -- A Files purge owed after commit.
    purge_due_at timestamptz,
    purge_reason text CHECK (purge_reason IN ('meeting_ineligible', 'retention')),
    purged_at timestamptz,
    first_seen_at timestamptz NOT NULL,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    UNIQUE (provider, provider_ref)
);

CREATE INDEX recording_conference_idx ON meetings.recording (conference_key, started_at);
CREATE INDEX recording_meeting_idx ON meetings.recording (meeting_id);
CREATE INDEX recording_open_idx ON meetings.recording (status)
    WHERE status IN ('discovered', 'unmatched', 'fetching', 'failed');

CREATE TABLE meetings.recording_source (
    recording_id uuid NOT NULL REFERENCES meetings.recording (id) ON DELETE CASCADE,
    connection_id uuid NOT NULL,
    owner_user_id uuid,
    account_is_organiser boolean NOT NULL DEFAULT false,
    seen_at timestamptz NOT NULL,
    PRIMARY KEY (recording_id, connection_id)
);

-- The daily prompt to reconnect Google for the Meet and Drive scopes (CC1b D6; used from G5).
ALTER TABLE meetings.user_pref
    ADD COLUMN reconnect_google_prompted_at timestamptz;
