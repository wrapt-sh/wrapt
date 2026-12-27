-- thread_harness: PL6 (ADR-0115, amendment A9). Expand only. The plugin harness versions a thread
-- pinned when its first binding was built: resume delivers exactly these versions, not whatever
-- is installed later. Written once per (thread, plugin); the previous release (N-1) neither reads
-- nor writes the table, and the binding it builds carries no harness content.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE threads.thread_harness (
    thread_id uuid NOT NULL REFERENCES threads.thread (id),
    plugin_id text NOT NULL CHECK (char_length(plugin_id) BETWEEN 1 AND 64),
    version text NOT NULL CHECK (char_length(version) BETWEEN 1 AND 64),
    sha256 text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    pinned_at timestamptz NOT NULL,
    PRIMARY KEY (thread_id, plugin_id)
);
