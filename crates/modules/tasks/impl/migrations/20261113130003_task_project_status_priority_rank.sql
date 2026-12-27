-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- task_project_status_priority_rank: the board order per project (ADR-0112, PJ3). Beside task_status_priority_rank, which stays until PJ8.
-- No IF NOT EXISTS on a concurrent index: it would hide an invalid index from a failed build.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY task_project_status_priority_rank ON tasks.task (platform_project_id, status, priority, rank) WHERE archived_at IS NULL AND deleted_at IS NULL;
