-- type_field_type_project_fk: a type field points at its type within one project (ADR-0112, PJ8c drop). NOT VALID: the next file checks the rows that exist.
-- The referenced columns are covered by the unique index task_type_project_key from PJ8c expand. The old foreign key on type_key alone stays until release 2.
-- Qualify every object with the crate's schema (tasks.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '120s';

-- squawk-ignore prefer-robust-stmts
ALTER TABLE tasks.type_field ADD CONSTRAINT type_field_type_project_fk FOREIGN KEY (project_id, type_key) REFERENCES tasks.task_type (project_id, key) NOT VALID;
