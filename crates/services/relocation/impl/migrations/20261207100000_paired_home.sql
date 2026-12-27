-- paired_home: a paired machine becomes Wrapt's home (OV4g2, ADR-0125 sections 3 to 5, plan D5).
-- Expand only (ADR-0003): two CHECK constraints are widened and four nullable columns are added.
--
-- * relocation.server.provider also accepts 'paired': the server is a machine already paired as a
--   runner, and Wrapt installs itself on it through the runner agent.
-- * relocation.attempt.via also accepts 'link': the move reaches its target over the paired
--   machine's runner link.
-- * relocation.server.pairing_id: the pairing (threads.runner_pairing.id) of a paired server. No
--   foreign key: the pairing lives in another module's schema (ADR-0002); the id is a reference.
--   One live server per pairing, so a machine never gets two installs at once.
-- * relocation.server.grant_id: the install grant the source issued for the row (the install's id
--   on the machine). install_step: where the install is, as the machine reports it.
-- * relocation.server.remove_grant: a removal of the install that was sent to the machine and
--   is not yet confirmed (the machine answers a removal before the root helper has run it); the
--   driver asks about it until the machine says it is done or refuses.
--
-- Down path: the previous release (N-1) never writes the new words or columns and ignores them.
-- To remove them after a rollback (no 'paired' or 'link' row may remain): DROP INDEX
-- relocation.server_live_pairing; ALTER TABLE relocation.server DROP COLUMN pairing_id, DROP
-- COLUMN grant_id, DROP COLUMN install_step, DROP COLUMN remove_grant; then put the two constraints back with the old
-- lists.
-- Qualify every object with the crate's schema (relocation.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- The provider and via checks are widened (a value is added, none removed). relocation.server and
-- relocation.attempt hold a handful of rows per instance, so the re-check scan is instant.
-- squawk-ignore ban-drop-constraint
ALTER TABLE relocation.server DROP CONSTRAINT IF EXISTS server_provider_check;
-- squawk-ignore constraint-missing-not-valid
ALTER TABLE relocation.server ADD CONSTRAINT server_provider_check
    CHECK (provider IN ('digitalocean', 'aws', 'kubernetes', 'own', 'paired'));

-- squawk-ignore ban-drop-constraint
ALTER TABLE relocation.attempt DROP CONSTRAINT IF EXISTS attempt_via_check;
-- squawk-ignore constraint-missing-not-valid
ALTER TABLE relocation.attempt ADD CONSTRAINT attempt_via_check
    CHECK (via IN ('https', 'home_network', 'reverse', 'link'));

ALTER TABLE relocation.server ADD COLUMN IF NOT EXISTS pairing_id uuid;
ALTER TABLE relocation.server ADD COLUMN IF NOT EXISTS grant_id uuid;
ALTER TABLE relocation.server ADD COLUMN IF NOT EXISTS install_step text;
ALTER TABLE relocation.server ADD COLUMN IF NOT EXISTS remove_grant uuid;

-- One live server per paired machine; a failed, gone, destroyed or released row frees it. The
-- table is tiny and sqlx runs this file in a transaction, where CONCURRENTLY is not allowed.
-- squawk-ignore require-concurrent-index-creation
CREATE UNIQUE INDEX IF NOT EXISTS server_live_pairing
    ON relocation.server (pairing_id)
    WHERE pairing_id IS NOT NULL
      AND state NOT IN ('failed', 'gone', 'destroyed', 'released');
