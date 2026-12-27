-- suspended_at: when a thread last became `suspended`, for the 12-day warning, the 14-day finish
-- and the hot-to-cold tiering of the lifecycle jobs (plan D11). Rows suspended before this column
-- existed read as NULL; the jobs fall back to updated_at for them.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.thread ADD COLUMN suspended_at timestamptz;
