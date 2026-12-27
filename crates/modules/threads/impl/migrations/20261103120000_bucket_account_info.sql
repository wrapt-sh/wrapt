-- bucket_account_info: a seat bucket remembers the account email its credential belongs to, where
-- its plan came from, and whether its label is a generated default (ADR-0054). Expand only: three
-- columns with defaults, so every existing row stays a manual bucket with its own label.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.capacity_bucket ADD COLUMN account_email text;
ALTER TABLE threads.capacity_bucket ADD COLUMN plan_source text NOT NULL DEFAULT 'manual' CHECK (plan_source IN ('credential', 'manual'));
ALTER TABLE threads.capacity_bucket ADD COLUMN label_auto boolean NOT NULL DEFAULT false;
