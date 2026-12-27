-- project_fk: the foreign keys from project_id to projects.project(id) (ADR-0112, PJ6). NOT VALID:
-- existing rows (null, read as Default until the contract step) are not checked, new and updated rows are.
-- VALIDATE CONSTRAINT runs in a later migration once every row has a project (PJ8). The projects schema is
-- created by a migrator that runs before this one.
-- Qualify every object with the crate's schema (outreach.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE outreach.draft
    ADD CONSTRAINT draft_project_fk FOREIGN KEY (project_id) REFERENCES projects.project (id) NOT VALID;
ALTER TABLE outreach.send_request
    ADD CONSTRAINT send_request_project_fk FOREIGN KEY (project_id) REFERENCES projects.project (id) NOT VALID;
