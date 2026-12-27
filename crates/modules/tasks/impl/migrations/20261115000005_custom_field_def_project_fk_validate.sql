-- custom_field_def_project_fk_validate: contract step of ADR-0112 (PJ8a). Checks the rows that exist against the foreign key
-- added NOT VALID in the expand step. The not-null file before it gave every row a project, so none is an orphan.
-- VALIDATE takes only a share-update-exclusive lock, so reads and writes go on.
-- Qualify every object with the crate's schema (tasks.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '120s';

ALTER TABLE tasks.custom_field_def VALIDATE CONSTRAINT custom_field_def_project_fk;
