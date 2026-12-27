-- workflow_run_compensate: persist the starting binary's resolved compensation route (SV9 D8).
-- Qualify every object with the crate's schema (jobs.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE jobs.workflow_run ADD COLUMN compensate jsonb;
