-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- task_drop_old_project_index: contract step of ADR-0112 (PJ8e). The index on the old
-- tasks.task.project_id (a Threads project id) goes before the column. The previous release (PJ8d)
-- neither reads nor writes that column. Dropped concurrently so task writes are not blocked.
-- Qualify every object with the crate's schema (tasks.<name>); see ADR-0003.
DROP INDEX CONCURRENTLY IF EXISTS tasks.task_project;
