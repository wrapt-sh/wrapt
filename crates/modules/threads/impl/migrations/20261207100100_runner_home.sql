-- runner_home: OV4g2 (ADR-0125, plan 2026-12-07-ov4g2-paired-home D8, review M1). Expand only
-- (ADR-0003).
--
-- * threads.runner_pairing.home_reserved_at: when the pairing's machine was reserved as the home
--   of Wrapt. Written in the same transaction that issues the install grant, under the pairing
--   row's lock. While it is set, "Destroy server" and the unpair that retires the profile are
--   refused (`runner_server_home`). Cleared only by a successful removal of the install.
-- * threads.runner_pairing.home_server: the `relocation.server` row id the reservation was made
--   for (no foreign key: the relocation module owns that table, ADR-0002).
--
-- Both are nullable and have no default, so existing rows read null and the previous release
-- (N-1) keeps inserting without them. They live in the `threads` schema, so they move in the
-- bundle of a move.
--
-- The statements are idempotent, so the file can be run again.
--
-- Down path: the previous release (N-1) ignores the columns, so rolling back needs no data
-- change. To remove them after a rollback: ALTER TABLE threads.runner_pairing DROP COLUMN
-- home_reserved_at, DROP COLUMN home_server.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.runner_pairing
    ADD COLUMN IF NOT EXISTS home_reserved_at timestamptz,
    ADD COLUMN IF NOT EXISTS home_server uuid;
