-- cloud_server burst: OV5c (ADR-0125 section 6, plan 2026-12-05-ov5c-burst-runners D1). Expand only
-- (ADR-0003).
--
-- * threads.cloud_server.burst: the server is a temporary runner an admin started and will remove.
--   Nothing acts on the mark; it only decides whether Admin shows idle time and cost for it.
-- * threads.cloud_server.last_busy_at: the last time the reconcile job saw work on a burst
--   server's profiles. Sampled by the job once a minute, and it is the only input to "idle since"
--   besides the time the newest member joined.
-- * threads.cloud_server.billing_ended_at: when the provider's resource stopped existing,
--   independent of admin cleanup (destroy confirmed, found deleted, deleted during creation). Set
--   once, never overwritten. It bounds the cost estimate.
--
-- No person reference is added (ADR-0019).
--
-- The statements are idempotent, so the file can be run again.
--
-- Down path: the previous release (N-1) inserts and reads rows without these columns (`burst`
-- defaults to false, the others to NULL), so rolling back needs no data change. To remove them
-- after a rollback: ALTER TABLE threads.cloud_server DROP COLUMN burst, DROP COLUMN last_busy_at,
-- DROP COLUMN billing_ended_at.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.cloud_server ADD COLUMN IF NOT EXISTS burst boolean NOT NULL DEFAULT false;
ALTER TABLE threads.cloud_server ADD COLUMN IF NOT EXISTS last_busy_at timestamptz;
ALTER TABLE threads.cloud_server ADD COLUMN IF NOT EXISTS billing_ended_at timestamptz;
