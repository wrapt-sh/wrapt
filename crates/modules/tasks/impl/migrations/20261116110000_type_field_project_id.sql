-- type_field_project_id: a task type's field mapping belongs to the project of its type (ADR-0112, PJ8c drop, release 1 of 3). Nullable and additive: the previous binary never names it.
-- Qualify every object with the crate's schema (tasks.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '120s';

-- squawk-ignore prefer-robust-stmts
ALTER TABLE tasks.type_field ADD COLUMN project_id uuid;
