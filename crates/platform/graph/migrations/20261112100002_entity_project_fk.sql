-- entity_project_fk: the foreign key from graph.entity.project_id to projects.project(id) (ADR-0112,
-- PJ1a). NOT VALID: existing rows (null, read as Default until the contract step) are not checked, new
-- and updated rows are. VALIDATE CONSTRAINT runs in a later migration once every row has a project
-- (the backfill, PJ3 to PJ7). A separate file after the column, because the projects schema is created
-- by another migrator that runs before graph's.
-- Qualify every object with the crate's schema (graph.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE graph.entity
    ADD CONSTRAINT entity_project_fk FOREIGN KEY (project_id) REFERENCES projects.project (id) NOT VALID;
