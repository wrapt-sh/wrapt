-- project_fk: the foreign keys from project_id to projects.project(id) (ADR-0112, PJ6). NOT VALID:
-- existing rows (null, read as Default until the contract step) are not checked, new and updated rows are.
-- VALIDATE CONSTRAINT runs in a later migration once every row has a project (PJ8). The projects schema is
-- created by a migrator that runs before this one.
-- Qualify every object with the crate's schema (crm.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE crm.pipeline
    ADD CONSTRAINT pipeline_project_fk FOREIGN KEY (project_id) REFERENCES projects.project (id) NOT VALID;
ALTER TABLE crm.company
    ADD CONSTRAINT company_project_fk FOREIGN KEY (project_id) REFERENCES projects.project (id) NOT VALID;
ALTER TABLE crm.company_domain
    ADD CONSTRAINT company_domain_project_fk FOREIGN KEY (project_id) REFERENCES projects.project (id) NOT VALID;
ALTER TABLE crm.person
    ADD CONSTRAINT person_project_fk FOREIGN KEY (project_id) REFERENCES projects.project (id) NOT VALID;
ALTER TABLE crm.person_email
    ADD CONSTRAINT person_email_project_fk FOREIGN KEY (project_id) REFERENCES projects.project (id) NOT VALID;
ALTER TABLE crm.custom_field_def
    ADD CONSTRAINT custom_field_def_project_fk FOREIGN KEY (project_id) REFERENCES projects.project (id) NOT VALID;
ALTER TABLE crm.web_day_asof
    ADD CONSTRAINT web_day_asof_project_fk FOREIGN KEY (project_id) REFERENCES projects.project (id) NOT VALID;
ALTER TABLE crm.signal_rule
    ADD CONSTRAINT signal_rule_project_fk FOREIGN KEY (project_id) REFERENCES projects.project (id) NOT VALID;
