-- entity_project_id: the home project of a graph entity (ADR-0112, PJ1a).
-- Expand step only: the column is nullable with no default, so the previous binary (N-1) still inserts rows
-- without it; a null is read as the Default project until the contract step. The foreign key to
-- projects.project(id) is a separate later migration (NOT VALID), because the projects schema is created by
-- another migrator that runs before graph's FK migration. Backfill is a batched function, not SQL (ADR-0003).
-- Qualify every object with the crate's schema (graph.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE graph.entity ADD COLUMN project_id uuid NULL;
