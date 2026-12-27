-- type_field_type_project_fk_validate: checks the rows that exist against the composite foreign key added NOT VALID in the file before (ADR-0112, PJ8c drop).
-- VALIDATE takes only a share-update-exclusive lock, so reads and writes go on.
-- Qualify every object with the crate's schema (tasks.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '120s';

ALTER TABLE tasks.type_field VALIDATE CONSTRAINT type_field_type_project_fk;
