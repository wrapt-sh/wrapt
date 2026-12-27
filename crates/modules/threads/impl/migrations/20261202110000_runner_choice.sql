-- runner_choice: OV4e (ADR-0125 sections 2, 3 and 6, plan D5 and D11). Expand only (ADR-0003).
--
-- Four nullable-or-defaulted columns on threads.runner_profile, all metadata-only on PostgreSQL 17:
-- * draining_since: set while an administrator drains the runner. The profile stays enabled, so
--   threads already pinned to it keep being served; no new thread may choose it.
-- * retired_at: set when the runner is unpaired (retired). It is kept for history; it never
--   serves, is chosen or is changed again.
-- * retired_accounts: the control-plane service-account NAMES to sign out after the unpair (each
--   one bound to no other non-retired profile), so a failed revocation can be retried.
-- * accounts_signed_out_at: when those accounts' tokens were revoked.
--
-- No backfill: every existing row is neither draining nor retired.
--
-- The statements are idempotent, so the file can be run again.
--
-- Down path: the previous release (N-1) does not read the columns, so rolling back needs no data
-- change. To remove them after a rollback: ALTER TABLE threads.runner_profile DROP COLUMN
-- draining_since, DROP COLUMN retired_at, DROP COLUMN retired_accounts, DROP COLUMN
-- accounts_signed_out_at.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.runner_profile
    ADD COLUMN IF NOT EXISTS draining_since timestamptz,
    ADD COLUMN IF NOT EXISTS retired_at timestamptz,
    ADD COLUMN IF NOT EXISTS retired_accounts text[] NOT NULL DEFAULT '{}',
    ADD COLUMN IF NOT EXISTS accounts_signed_out_at timestamptz;
