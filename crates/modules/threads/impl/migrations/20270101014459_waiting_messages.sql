-- waiting_messages: a chat message that waits while its container stops moves along to the next
-- generation (ADR-0052). Expand only (ADR-0003): nullable columns without a default, so no table
-- rewrite.
--
--   message_seq  on a `send`: the thread event of the message it carries. Only such a command moves
--                along. Null on every other command, on the thread's first message (admission queues
--                that one again by itself) and on every row written before this migration, so nothing
--                that was lost earlier starts to run.
--   fetched_at   when a driver first got the command. A fetched and unconfirmed message is never run
--                again by itself: the agent may have acted on it.
--   wakes        true: once the container is down, the message resumes the thread; false: it did
--                that, or a person suspended the thread after it was written; null: neither.
-- No person reference, no secret, no row content.
--
-- Down path: the previous release (N-1) ignores the columns, so rolling back needs no data change.
-- To remove them after a rollback: ALTER TABLE threads.driver_command DROP COLUMN message_seq,
-- DROP COLUMN fetched_at, DROP COLUMN wakes.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.driver_command
    ADD COLUMN message_seq bigint,
    ADD COLUMN fetched_at timestamptz,
    ADD COLUMN wakes boolean;
