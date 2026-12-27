-- subagent: the subagents of a thread (TC7, ADR-0052 "As built (TC7 subagents)").
-- Expand only (ADR-0003): three additive changes; no existing column or row changes.
--   threads.event.parent      the tool-use id of the subagent that produced the event (NULL for
--                             the main agent's events and for every event stored before this).
--   threads.approval.subagent the `parent` of the approval.requested event (NULL when the main
--                             agent or the MCP tool asked).
--   threads.subagent          one row per subagent-family tool call of the live generation,
--                             written by the event ingest. `waiting` is never stored: it is
--                             derived when read from a pending approval of the subagent.
-- No index on threads.event.parent: a subagent's events are read within the span
-- started_seq .. finished_seq on the primary key.
--
-- Down path: the previous release ignores the new columns and the table; to remove them after a
-- rollback: DROP TABLE threads.subagent; ALTER TABLE threads.approval DROP COLUMN subagent;
-- ALTER TABLE threads.event DROP COLUMN parent.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- No CHECK on threads.event.parent: on this partitioned table it would be verified against every
-- existing row under ACCESS EXCLUSIVE; the ingest keeps only a parent of 1 to 200 characters.
ALTER TABLE threads.event ADD COLUMN parent text;
ALTER TABLE threads.approval ADD COLUMN subagent text CHECK (char_length(subagent) BETWEEN 1 AND 200);

CREATE TABLE threads.subagent (
    thread_id uuid NOT NULL REFERENCES threads.thread (id),
    tool_use_id text NOT NULL CHECK (char_length(tool_use_id) BETWEEN 1 AND 200),
    kind text NOT NULL CHECK (char_length(kind) BETWEEN 1 AND 100),
    title text NOT NULL CHECK (char_length(title) <= 500),
    status text NOT NULL CHECK (status IN ('running', 'done', 'failed', 'stopped')),
    started_at timestamptz NOT NULL,
    finished_at timestamptz,
    started_seq bigint NOT NULL,
    finished_seq bigint,
    PRIMARY KEY (thread_id, tool_use_id)
);
