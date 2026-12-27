-- value_project_id: the project of a settings override (ADR-0112, PJ1a).
-- Expand step only: a nullable column. The primary key stays (key), because the previous binary (N-1)
-- upserts with ON CONFLICT (key); per-project override rows are not written until the contract step
-- swaps the key. Every existing row is a workspace value (project_id null).
-- Qualify every object with the crate's schema (settings.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE settings.value ADD COLUMN project_id uuid NULL;
