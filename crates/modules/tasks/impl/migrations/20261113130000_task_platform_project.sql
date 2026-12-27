-- task_platform_project: the platform project of a task, label, task type and custom field
-- definition (ADR-0112, PJ3). Expand step only: nullable columns with no default, so the previous
-- binary (N-1) still inserts rows without them (a compatibility trigger stamps the first project,
-- see 20261113130020). The old tasks.task.project_id (the Threads project) is untouched and frozen.
-- The foreign keys are NOT VALID: new and updated rows are checked, existing rows (null until the
-- backfill) are not; the contract step (PJ8) validates them. The projects schema is created by a
-- migrator that runs before this one.
-- Qualify every object with the crate's schema (tasks.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE tasks.task ADD COLUMN platform_project_id uuid NULL;
ALTER TABLE tasks.label ADD COLUMN project_id uuid NULL;
ALTER TABLE tasks.task_type ADD COLUMN project_id uuid NULL;
ALTER TABLE tasks.custom_field_def ADD COLUMN project_id uuid NULL;

ALTER TABLE tasks.task
    ADD CONSTRAINT task_platform_project_fk FOREIGN KEY (platform_project_id) REFERENCES projects.project (id) NOT VALID;
ALTER TABLE tasks.label
    ADD CONSTRAINT label_project_fk FOREIGN KEY (project_id) REFERENCES projects.project (id) NOT VALID;
ALTER TABLE tasks.task_type
    ADD CONSTRAINT task_type_project_fk FOREIGN KEY (project_id) REFERENCES projects.project (id) NOT VALID;
ALTER TABLE tasks.custom_field_def
    ADD CONSTRAINT custom_field_def_project_fk FOREIGN KEY (project_id) REFERENCES projects.project (id) NOT VALID;
