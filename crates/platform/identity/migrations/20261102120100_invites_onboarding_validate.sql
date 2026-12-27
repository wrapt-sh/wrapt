-- invites_onboarding_validate: validates the invited_by foreign key in its own transaction, after the
-- NOT VALID constraint of 20261102120000_invites_onboarding.sql.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE identity."user" VALIDATE CONSTRAINT user_invited_by_fkey;
