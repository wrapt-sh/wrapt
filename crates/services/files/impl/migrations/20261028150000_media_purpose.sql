-- media_purpose: the `media` purpose and server-side streaming ingest (CC1b D5, ADR-0014, ADR-0041).
-- Qualify every object with the crate's schema (files.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- The replacement CHECK admits every value the old one did and adds `media`, so dropping it
-- removes no guarantee existing rows rely on.
-- squawk-ignore ban-drop-constraint
ALTER TABLE files.object DROP CONSTRAINT object_purpose_check;
ALTER TABLE files.object
    ADD CONSTRAINT object_purpose_check CHECK (purpose IN ('attachment', 'image', 'media')) NOT VALID;

-- The logical identity of a server-side ingest under its owner: <artefact>/<version>/<filename>.
-- NULL for files uploaded through the REST API.
ALTER TABLE files.object ADD COLUMN ingest_ref text;

-- One live row per identity; a tombstone (deleted) frees the identity.
-- Development only (ADR-0092): the table is small, the ordinary migration transaction is fine.
-- squawk-ignore require-concurrent-index-creation
CREATE UNIQUE INDEX object_ingest_ref_idx ON files.object (owner_id, ingest_ref)
    WHERE ingest_ref IS NOT NULL AND status <> 'deleted';

-- One row per attempt of a server-side ingest, written right after the multipart upload exists
-- and before the first part, so that a crash or a cancelled job leaves something to abort.
CREATE TABLE files.ingest_attempt (
    id uuid PRIMARY KEY,
    object_id uuid NOT NULL REFERENCES files.object (id),
    bucket text NOT NULL,
    -- This attempt's own key; no other attempt ever writes it.
    key text NOT NULL,
    upload_id text NOT NULL,
    state text NOT NULL CHECK (state IN ('open', 'published', 'aborted')),
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL
);
-- The sweep's scan of stale open attempts.
CREATE INDEX ingest_attempt_open_idx ON files.ingest_attempt (created_at) WHERE state = 'open';
CREATE INDEX ingest_attempt_object_idx ON files.ingest_attempt (object_id);
