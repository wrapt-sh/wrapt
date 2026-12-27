-- type_field_contract_project_not_null: contract step of ADR-0112 (PJ8c types fk, release 3 of 3). Every type field row now carries the project of its type (release 1 backfilled, release 2 seeds set it). This file finishes a tail (a row written without a project) by giving it the first project when that project has the type, then makes the column NOT NULL so it can be part of the primary key.
-- One transaction: when a lock cannot be had in 5 s, the 120 s limit is hit, a NULL is written between the UPDATE and SET NOT NULL, or the type is not in the first project (the foreign key type_field_type_project_fk refuses the update), it rolls back whole rather than half-apply.
-- squawk-ignore-file adding-not-nullable-field
-- Qualify every object with the crate's schema (tasks.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '120s';

UPDATE tasks.type_field tf SET project_id = '01930000-0000-7000-8000-00000000de01' FROM tasks.task_type tt WHERE tt.project_id = '01930000-0000-7000-8000-00000000de01' AND tt.key = tf.type_key AND tf.project_id IS NULL;
ALTER TABLE tasks.type_field ALTER COLUMN project_id SET NOT NULL;
