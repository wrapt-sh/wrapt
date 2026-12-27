-- agent_catalog_check: when a check of an agent's models on this computer was started (ADR-0118).
-- Expand only (ADR-0003): one new
-- nullable column without a default, so no table rewrite.
--
--   checking_since  set when a person opens the model menu and a check of the agent is enqueued;
--                   null again when the check writes its outcome. One older than 75 seconds is a
--                   lost check: it counts as failed and another may start.
-- No person reference, no secret, no row content.
--
-- Down path: the previous release (N-1) ignores the column, so rolling back needs no data change.
-- To remove it after a rollback: ALTER TABLE threads.agent_catalog DROP COLUMN checking_since.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.agent_catalog ADD COLUMN checking_since timestamptz;
