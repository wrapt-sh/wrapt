-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- task_platform_project_idx: the tasks of a project (ADR-0112, PJ3).
-- No IF NOT EXISTS on a concurrent index: it would hide an invalid index from a failed build.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY task_platform_project_idx ON tasks.task (platform_project_id);
