-- thread.loop_run: the facts of the run a `loop_run` thread serves (AG6d plan D2, D14, D15): the
-- run's scopes, data classes, integrations, toolsets, policies, exact tools, deadline, version,
-- mode, the skills, and the pending first input and session markers. NULL for interactive threads.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.thread ADD COLUMN loop_run jsonb;
