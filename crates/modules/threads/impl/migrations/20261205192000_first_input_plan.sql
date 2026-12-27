-- first_input_plan: a held first message keeps *Plan first* (threads-composer TC6 with TC5,
-- ADR-0052). Expand only (ADR-0003).
--
-- * threads.thread.first_input_plan: whether the first message held in `first_input_draft` (a
--   new thread with files, `CreateThread.hold_first_input`) was created with `plan_first`, so
--   its release stores the message with `plan` and sends it as a plan turn. false for every other
--   thread, and reset when the draft is released.
--
-- The column is cheap: a constant default. No backfill: it ships with the held drafts
-- (`20261205183000_message_attachment.sql`), so no draft predates it.
--
-- Down path: the previous release (N-1) ignores the column, so rolling back needs no data change.
-- To remove it after a rollback: ALTER TABLE threads.thread DROP COLUMN first_input_plan.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.thread
    ADD COLUMN IF NOT EXISTS first_input_plan boolean NOT NULL DEFAULT false;
