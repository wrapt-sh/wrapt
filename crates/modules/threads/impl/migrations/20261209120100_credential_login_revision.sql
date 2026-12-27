-- credential_login_revision: ADR-0054 "Amendment (2026-12-09)", plan 2026-12-09-codex-shared-login
-- D9. Expand only (ADR-0003).
--
-- * threads.pool_credential.login_revision: the revision of the login a credential holds. An
--   administrator's `set_credential` stores a new login in place (same id) and raises it; a
--   write-back (Codex refreshed the same login) never changes it. The seat delivery carries it,
--   threadd keeps one shared Codex file per login on a host runner, and a write-back of an older
--   login than the stored one changes nothing.
--
-- NOT NULL with a constant default, so existing rows read 1 and the previous release (N-1) keeps
-- inserting without it.
--
-- The statement is idempotent, so the file can be run again.
--
-- Down path: the previous release (N-1) ignores the column. To remove it after a rollback:
-- ALTER TABLE threads.pool_credential DROP COLUMN login_revision.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.pool_credential
    ADD COLUMN IF NOT EXISTS login_revision bigint NOT NULL DEFAULT 1;
