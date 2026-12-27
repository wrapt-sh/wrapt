-- person_ensure_key: `ensure_person` retries are made safe by a request key. A person created for
-- a campaign partner keeps origin 'manual' (a new Origin value would break the shared enum).
-- The unique index is in the next migration (CREATE INDEX CONCURRENTLY).
SET lock_timeout = '5s';
SET statement_timeout = '30s';

ALTER TABLE crm.person ADD COLUMN ensure_key text;
