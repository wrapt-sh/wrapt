-- projects_adoption: Loops adopts platform projects (ADR-0112, PJ5). Expand only. A loop and a run
-- each carry `project_id` (the run's own copy serves "all runs in a project" without a join). Both
-- columns are nullable, so the previous release (N-1) still inserts; the migrate job
-- `loops.projects_backfill` fills the rows that exist with the first project ("Default", the fixed
-- id of the registry's first migration), and N writes it on every insert. A null is read as the
-- first project until the contract step. The versions, triggers, run events and outputs inherit
-- the project of their loop or run and have no column of their own.
-- Qualify every object with the crate's schema (loops.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE loops.loop ADD COLUMN project_id uuid NULL;
ALTER TABLE loops.run ADD COLUMN project_id uuid NULL;
