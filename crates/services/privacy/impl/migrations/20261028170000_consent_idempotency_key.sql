-- consent_idempotency_key: a caller's key makes a consent write repeatable (CC1b plan D10, review M6).
-- Expand step only: the column is nullable, so the previous binary keeps inserting without it.
-- Qualify every object with the crate's schema (privacy.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE privacy.consent ADD COLUMN idempotency_key text;
