-- project_fk: foreign keys from the two project columns to projects.project(id) (ADR-0112, PJ7). The
-- projects migrator runs before the modules' (crates/platform/db/migrators.toml), so the key is allowed.
-- NOT VALID: rows with no project (read as the first project until the contract step) are not checked,
-- new and updated rows are; VALIDATE CONSTRAINT runs in the contract step once the backfill is done.
-- Qualify every object with the crate's schema (product.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE product.dashboard
    ADD CONSTRAINT dashboard_project_fk FOREIGN KEY (project_id) REFERENCES projects.project (id) NOT VALID;
ALTER TABLE product.saved_insight
    ADD CONSTRAINT saved_insight_project_fk FOREIGN KEY (project_id) REFERENCES projects.project (id) NOT VALID;
