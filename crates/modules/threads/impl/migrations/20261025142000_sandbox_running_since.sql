-- sandbox.running_since: when the sandbox last entered `ready` (NULL while it is not). The state
-- report folds the closed interval into `running_seconds` on leaving `ready`, and the thread view
-- adds the open one (THR-FR-110, plan D17).
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.sandbox ADD COLUMN running_since timestamptz;
