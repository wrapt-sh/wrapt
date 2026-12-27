-- server_fingerprint: a server on the home network that a move creates is connected only with the
-- fingerprint it printed (ADR-0125 R1, plan 2026-12-18-move-home-fingerprint D4).
-- Expand only (ADR-0003): two nullable columns are added.
--
-- * relocation.server.fingerprint: the fingerprint of the new server's target key that the admin
--   typed and the source verified, written in the transaction that creates the move's draft.
-- * relocation.server.connect_until: the lease of the one connect that runs for the row
--   (POST /api/v1/admin/move/servers/{id}:connect); NULL when none runs. A lease a stopped process
--   left runs out by itself; any state change clears it.
--
-- Down path: the previous release (N-1) never reads or writes them. To remove them after a
-- rollback: ALTER TABLE relocation.server DROP COLUMN fingerprint, DROP COLUMN connect_until.
-- Qualify every object with the crate's schema (relocation.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE relocation.server ADD COLUMN IF NOT EXISTS fingerprint text;
ALTER TABLE relocation.server ADD COLUMN IF NOT EXISTS connect_until timestamptz;
