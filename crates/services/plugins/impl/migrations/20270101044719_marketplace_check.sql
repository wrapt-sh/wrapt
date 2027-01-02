-- When a marketplace was last read, by hand or by the daily check, and why that did not work:
-- `{code, message, details}`, empty after a check that worked. Expand only: nullable columns, no
-- default, no rewrite; the previous release neither reads nor writes them.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE plugins.marketplace
    ADD COLUMN checked_at timestamptz,
    ADD COLUMN check_error jsonb;
