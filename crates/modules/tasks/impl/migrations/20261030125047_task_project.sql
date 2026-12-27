-- task_project: an optional project on a task (plan 2026-10-30-tasks-new-task-dialog, ADR-0030).
-- No foreign key: the project lives in the threads schema and ADR-0002 and ADR-0003 forbid
-- cross-schema keys. The service validates it through the Threads contract when it is set.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE tasks.task ADD COLUMN project_id uuid;
