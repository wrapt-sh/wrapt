-- runner_pairing_moved: OV4g (ADR-0125 section 5, plan 2026-12-05-ov4g-move-wrapt D5). Expand
-- only (ADR-0003).
--
-- * threads.runner_pairing.moved_acked_at: when the machine behind the pairing acknowledged that
--   Wrapt moved (the `moved_ack` line of link version 2, sent only after the runner stored its
--   new configuration). Null until then. The moved server's notifier tells every confirmed
--   pairing with a link direction until this is set, and the deletion of the moved database
--   waits on it.
-- * threads.runner_pairing.moved_to: the origin the machine acknowledged.
--
-- Both are nullable and have no default, so existing rows read null and the previous release
-- (N-1) keeps inserting without them. `link_detail` is free text and `link_state` already allows
-- `waiting` and `unreachable`, so the new details `moved` and `needs_relay` need no constraint
-- change.
--
-- The statements are idempotent, so the file can be run again.
--
-- Down path: the previous release (N-1) ignores the columns, so rolling back needs no data
-- change. To remove them after a rollback: ALTER TABLE threads.runner_pairing DROP COLUMN
-- moved_acked_at, DROP COLUMN moved_to.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.runner_pairing
    ADD COLUMN IF NOT EXISTS moved_acked_at timestamptz,
    ADD COLUMN IF NOT EXISTS moved_to text;
