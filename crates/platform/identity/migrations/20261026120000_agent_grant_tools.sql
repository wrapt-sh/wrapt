-- agent_grant_tools: an exact tool list on agent grants (AG6d D7, ADR-0012). NULL means no list (thread,
-- probe and worker grants as before); otherwise entries are `toolset:<id>` or `tool:<name>`.
-- Qualify every object with the crate's schema (identity.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE identity.agent_grant ADD COLUMN tools text[];
