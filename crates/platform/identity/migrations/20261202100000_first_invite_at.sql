-- first_invite_at: when the instance sent its first invite (OV5d, ADR-0125 section 7).
-- Expand only (ADR-0003): one nullable column on the singleton `identity.instance` row. It is set
-- in the transaction of the first successful invite insert, so the retention sweep of old invite
-- rows can never make an instance pending again. Old code never reads or writes it.
-- The backfill marks an instance that has invited already: any invite row exists, or two or more
-- active non-system people exist. It is idempotent (column IF NOT EXISTS, only null rows move).
-- Qualify every object with the crate's schema (ADR-0003).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE identity.instance ADD COLUMN IF NOT EXISTS first_invite_at timestamptz NULL;

UPDATE identity.instance
   SET first_invite_at = now()
 WHERE first_invite_at IS NULL
   AND (EXISTS (SELECT 1 FROM identity.invite)
        OR (SELECT count(*) FROM identity."user" u
             WHERE u.status = 'active' AND NOT u.is_system) >= 2);
