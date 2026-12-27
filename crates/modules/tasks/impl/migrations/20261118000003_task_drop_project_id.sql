-- task_drop_project_id: contract step of ADR-0112 (PJ8e). The old tasks.task.project_id held a Threads
-- project id; the scope column is platform_project_id for good. The previous release (PJ8d) neither
-- reads nor writes it (its INSERT names platform_project_id only). Rolling back two releases past
-- this is not promised: the PJ8d binary is the floor.
-- Qualify every object with the crate's schema (tasks.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- squawk-ignore ban-drop-column
ALTER TABLE tasks.task DROP COLUMN IF EXISTS project_id;
