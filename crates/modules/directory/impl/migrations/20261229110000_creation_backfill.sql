-- creation_backfill: the back-fills of the creation sources (ADR-0126 section 6). An
-- administrator's preview and the run it starts are one row: the counts that were shown, who
-- asked, and how far the job got. Ids and counts only. Expand only: a new table, which the
-- previous release neither reads nor writes (ADR-0003, N-1), so no foreign key ties a row to
-- `creation_source`, whose rows that release deletes on its own.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE directory.creation_backfill (
    id uuid PRIMARY KEY,
    source text NOT NULL,
    statement_version text NOT NULL,
    state text NOT NULL CHECK (state IN ('previewed', 'running', 'finished', 'stopped', 'failed')),
    requested_by uuid NOT NULL REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    -- What the preview counted.
    eligible bigint NOT NULL,
    erased bigint NOT NULL,
    known bigint NOT NULL,
    excluded bigint NOT NULL,
    outside_retention bigint NOT NULL,
    -- What the run did, with the place of the last record it handled.
    place text,
    made bigint NOT NULL DEFAULT 0,
    met_erased bigint NOT NULL DEFAULT 0,
    met_known bigint NOT NULL DEFAULT 0,
    met_excluded bigint NOT NULL DEFAULT 0,
    started_at timestamptz,
    moved_at timestamptz,
    finished_at timestamptz
);

CREATE UNIQUE INDEX creation_backfill_running_idx
    ON directory.creation_backfill (source) WHERE state = 'running';
CREATE INDEX creation_backfill_source_idx ON directory.creation_backfill (source, created_at);
