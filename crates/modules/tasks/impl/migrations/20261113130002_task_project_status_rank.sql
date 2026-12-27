-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- task_project_status_rank: live rank uniqueness per project and status (ADR-0112, PJ3). Beside the global task_live_status_rank, which stays until PJ8 because N-1 relies on it.
-- No IF NOT EXISTS on a concurrent index: it would hide an invalid index from a failed build.
-- squawk-ignore prefer-robust-stmts
CREATE UNIQUE INDEX CONCURRENTLY task_project_status_rank ON tasks.task (platform_project_id, status, rank) WHERE archived_at IS NULL AND deleted_at IS NULL;
