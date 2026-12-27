-- first_input: threads-composer TC3 (E3, `CreateThread.message` is the first turn). Expand only
-- (ADR-0003).
--
-- Two columns on threads.thread, both metadata-only on PostgreSQL 17 (a constant default):
-- * first_input_seq: the seq of the stored chat message the agent has not taken yet (the first
--   input of any thread, not only of a loop run); NULL once taken or when there is none;
-- * session_started: true once the agent took its first input, or once the thread had chat
--   events before this release, so later bindings resume the agent session instead of starting
--   a new one.
--
-- Backfill: first_input_seq from loop_run -> 'first_input_seq' where it is a JSON number;
-- session_started = true for loop runs whose loop_run ->> 'session_started' is 'true' and for
-- every other thread with last_seq > 0 (an interactive thread with chat events resumed by that
-- rule, so it keeps resuming).
--
-- The `first_input_seq` and `session_started` keys of the loop_run column are NOT removed here:
-- the previous release (N-1) reads them, and ADR-0003 allows a removal only in a later deploy.
-- This release writes both the columns and the keys; a later contract step removes the keys
-- once no N-1 binary runs.
--
-- The statements are idempotent, so the file can be run again; the backfill only sets what is
-- still unset.
--
-- Down path: N-1 ignores both columns, so rolling back needs no data change. To remove them
-- after a rollback: ALTER TABLE threads.thread DROP COLUMN first_input_seq,
-- DROP COLUMN session_started.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.thread
    ADD COLUMN IF NOT EXISTS first_input_seq bigint,
    ADD COLUMN IF NOT EXISTS session_started boolean NOT NULL DEFAULT false;

UPDATE threads.thread
SET first_input_seq = (loop_run ->> 'first_input_seq')::bigint
WHERE first_input_seq IS NULL
  AND loop_run IS NOT NULL
  AND jsonb_typeof(loop_run -> 'first_input_seq') = 'number';

UPDATE threads.thread
SET session_started = true
WHERE NOT session_started
  AND ((loop_run IS NOT NULL AND (loop_run -> 'session_started') = 'true'::jsonb)
       OR (loop_run IS NULL AND last_seq > 0));
