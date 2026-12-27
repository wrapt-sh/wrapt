-- task_drop_project_triggers: contract step of ADR-0112 (PJ8e). The PJ3 compatibility triggers
-- (20261113130020) stamped the first project on rows the PJ2-era binary inserted without one. The
-- previous release (PJ8d) writes the project explicitly on tasks and labels, and task types and
-- custom field definitions have no runtime writer, so the triggers and their functions go.
-- Qualify every object with the crate's schema (tasks.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

DROP TRIGGER IF EXISTS task_stamp_project ON tasks.task;
DROP TRIGGER IF EXISTS label_stamp_project ON tasks.label;
DROP TRIGGER IF EXISTS task_type_stamp_project ON tasks.task_type;
DROP TRIGGER IF EXISTS custom_field_def_stamp_project ON tasks.custom_field_def;
-- squawk-ignore ban-drop-function
DROP FUNCTION IF EXISTS tasks.stamp_platform_project();
-- squawk-ignore ban-drop-function
DROP FUNCTION IF EXISTS tasks.stamp_project();
