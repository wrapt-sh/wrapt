-- message_attachment: threads-composer TC6 (E7, ADR-0014 note, ADR-0052 amendment). Expand only
-- (ADR-0003).
--
-- * threads.message_attachment: the files a chat message names, one row per file. A file
--   belongs to one message at most, so `file_id` is the primary key; the guard "named by an
--   earlier message" is this key, and the internal route that serves a file to the thread's own
--   guest reads this table. File names are not stored here: they live in the `message.user`
--   event payload, which the privacy handler already treats. Rows go with their thread.
--     file_id     the files-service id (no foreign key: Files is another module's schema)
--     thread_id   the thread whose message names the file
--     seq         the `seq` of that message in the thread's chat
--     created_at  when the message was stored
-- * threads.thread.first_input_draft: the first message of a thread created with
--   `hold_first_input`, held until `POST /threads/{key}/first-input` releases it with its files
--   (or the `threads.first_input.release` sweep does, after 15 minutes). NULL for every other
--   thread. A partial index on `created_at` serves the sweep and holds only the held drafts.
--
-- No backfill: no thread holds a draft and no message names a file yet. The statements are
-- idempotent, so the file can be run again.
--
-- Down path: the previous release (N-1) ignores the new table and column, so rolling back needs
-- no data change. To remove them after a rollback: DROP TABLE threads.message_attachment;
-- DROP INDEX threads.thread_first_input_draft_idx; ALTER TABLE threads.thread DROP COLUMN
-- first_input_draft.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE IF NOT EXISTS threads.message_attachment (
    file_id uuid PRIMARY KEY,
    thread_id uuid NOT NULL REFERENCES threads.thread (id) ON DELETE CASCADE,
    seq bigint NOT NULL,
    created_at timestamptz NOT NULL
);

-- The new table is empty, so the short lock of a plain build is fine.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX IF NOT EXISTS message_attachment_thread_seq_idx
    ON threads.message_attachment (thread_id, seq);

ALTER TABLE threads.thread
    ADD COLUMN IF NOT EXISTS first_input_draft text;

-- The index starts empty (the column is NULL everywhere), so the build is a scan of the table
-- under a short lock.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX IF NOT EXISTS thread_first_input_draft_idx
    ON threads.thread (created_at) WHERE first_input_draft IS NOT NULL;
