-- project_fk: foreign keys from loops.loop.project_id and loops.run.project_id to
-- projects.project(id) (ADR-0112 "Scoping", PJ5). NOT VALID: new and updated rows are checked at
-- once; the next migration validates the rows that exist. The projects schema is created by a
-- migrator that runs before this one.
-- Qualify every object with the crate's schema (loops.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE loops.loop
    ADD CONSTRAINT loop_project_fk FOREIGN KEY (project_id)
    REFERENCES projects.project (id) NOT VALID;
ALTER TABLE loops.run
    ADD CONSTRAINT run_project_fk FOREIGN KEY (project_id)
    REFERENCES projects.project (id) NOT VALID;
