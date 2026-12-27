-- Console tunnel history, immutable recording chunks and per-incarnation previews (ADR-0053).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE console.tunnel (
    sandbox_id text NOT NULL,
    machine_id text NOT NULL,
    thread_id uuid NOT NULL,
    thread_key text NOT NULL,
    registered_at timestamptz NOT NULL,
    last_seen_at timestamptz NOT NULL,
    PRIMARY KEY (sandbox_id, machine_id)
);
CREATE TABLE console.recording_binding (
    recording_id uuid PRIMARY KEY,
    thread_id uuid NOT NULL,
    thread_key text NOT NULL,
    sandbox_id text NOT NULL,
    machine_id text NOT NULL,
    "window" text NOT NULL,
    pane text NOT NULL,
    created_at timestamptz NOT NULL
);
CREATE TABLE console.recording (
    recording_id uuid NOT NULL REFERENCES console.recording_binding (recording_id),
    -- squawk-ignore prefer-bigint-over-int
    seq integer NOT NULL CHECK (seq >= 0),
    thread_id uuid NOT NULL,
    thread_key text NOT NULL,
    sandbox_id text NOT NULL,
    machine_id text NOT NULL,
    "window" text NOT NULL,
    pane text NOT NULL,
    started_at timestamptz NOT NULL,
    ended_at timestamptz NOT NULL,
    bytes bigint NOT NULL CHECK (bytes >= 0),
    sha256 text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    state text NOT NULL CHECK (state IN ('pending', 'ready')),
    object_key text NOT NULL,
    created_at timestamptz NOT NULL,
    completed_at timestamptz,
    PRIMARY KEY (recording_id, seq),
    CHECK (ended_at >= started_at)
);
CREATE INDEX recording_ended_idx ON console.recording (ended_at);
-- Every issued staging key is bound to its chunk. Never accept arbitrary or cross-chunk keys.
CREATE TABLE console.recording_upload (
    staging_key text PRIMARY KEY,
    recording_id uuid NOT NULL,
    -- squawk-ignore prefer-bigint-over-int
    seq integer NOT NULL,
    created_at timestamptz NOT NULL,
    FOREIGN KEY (recording_id, seq) REFERENCES console.recording (recording_id, seq)
);
CREATE INDEX recording_upload_chunk_idx ON console.recording_upload (recording_id, seq);
CREATE TABLE console.preview (
    thread_id uuid NOT NULL,
    thread_key text NOT NULL,
    sandbox_id text NOT NULL,
    machine_id text NOT NULL,
    -- squawk-ignore prefer-bigint-over-int
    port integer NOT NULL CHECK (port BETWEEN 1025 AND 65535),
    process text NOT NULL,
    first_seen_at timestamptz NOT NULL,
    last_seen_at timestamptz NOT NULL,
    last_access_at timestamptz,
    PRIMARY KEY (thread_id, machine_id, port)
);
