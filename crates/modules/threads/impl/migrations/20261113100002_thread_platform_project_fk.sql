-- thread_platform_project_fk: the foreign key from threads.thread.platform_project_id to
-- projects.project(id) (ADR-0112 "Scoping", PJ5). NOT VALID: new and updated rows are checked at
-- once; the next migration validates the rows that exist. A separate file after the column; the
-- projects schema is created by another migrator that runs before this one.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.thread
    ADD CONSTRAINT thread_platform_project_fk FOREIGN KEY (platform_project_id)
    REFERENCES projects.project (id) NOT VALID;
