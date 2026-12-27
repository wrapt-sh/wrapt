-- pr_link live state: TC9a. Expand only. A linked pull request follows GitHub: `draft` is its
-- draft flag, `head_sha` its head commit and `provider_updated_at` GitHub's `updated_at` of the
-- state last applied (an older synced event changes nothing). The previous release (N-1) reads
-- and writes none of them; the defaults keep its inserts valid. The statements are idempotent,
-- so the file can be run again (the forward test does).
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.pr_link
    ADD COLUMN IF NOT EXISTS draft boolean NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS head_sha text,
    ADD COLUMN IF NOT EXISTS provider_updated_at timestamptz;
