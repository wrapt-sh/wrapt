-- session_archive: persist gzip agent session files for recovery (ADR-0052 decision 9).
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- One complete gzip file per session; the latest upload prunes that session's older rows in
-- the same transaction. Its original relative path is required when threadd restores it.
-- DML is supplied by run_all's default privileges; the existing derived-grants migration
-- already includes jobs.workflow_run, jobs.workflow_step and jobs.workflow_signal.
CREATE TABLE threads.session_archive (
    id uuid PRIMARY KEY,
    thread_id uuid NOT NULL REFERENCES threads.thread (id),
    agent text NOT NULL CHECK (agent IN ('claude', 'codex')),
    session_id text NOT NULL,
    path text NOT NULL CHECK (octet_length(path) BETWEEN 1 AND 512
        AND path NOT LIKE '/%' AND path !~ '(^|/)\.\.(/|$)'),
    sha256 text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    content bytea NOT NULL CHECK (octet_length(content) BETWEEN 2 AND 33554432
        AND substring(content FROM 1 FOR 2) = '\x1f8b'::bytea),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (thread_id, sha256)
);

CREATE INDEX session_archive_session ON threads.session_archive (thread_id, session_id, created_at DESC);

-- Relay parts remain here until assembly, replacement by a newer archive of the same
-- session, 24-hour cleanup, or the thread's transcript purge. The same default privileges
-- and existing workflow grants apply; no cross-module table access is added.
CREATE TABLE threads.session_archive_part (
    thread_id uuid NOT NULL REFERENCES threads.thread (id),
    archive_id uuid NOT NULL,
    -- part and parts are bounded by the archive's part limit (at most 64 parts, ADR-0052), so a
    -- 32-bit integer cannot overflow.
    -- squawk-ignore prefer-bigint-over-int
    part integer NOT NULL,
    -- squawk-ignore prefer-bigint-over-int
    parts integer NOT NULL CHECK (parts BETWEEN 1 AND 64),
    agent text NOT NULL CHECK (agent IN ('claude', 'codex')),
    session_id text NOT NULL,
    path text NOT NULL CHECK (octet_length(path) BETWEEN 1 AND 512
        AND path NOT LIKE '/%' AND path !~ '(^|/)\.\.(/|$)'),
    sha256 text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    content text NOT NULL CHECK (octet_length(content) BETWEEN 1 AND 786432),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (archive_id, part),
    CHECK (part >= 0 AND part < parts)
);

CREATE INDEX session_archive_part_session ON threads.session_archive_part (thread_id, session_id);
CREATE INDEX session_archive_part_expiry ON threads.session_archive_part (thread_id, created_at);
