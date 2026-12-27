-- no-transaction
-- thread_platform_project_idx: the threads of a project (ADR-0112, PJ5). Partial: rows with no
-- project (before the backfill) are not indexed. Built concurrently, so writes to threads.thread
-- are not blocked.
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY thread_platform_project_idx
    ON threads.thread (platform_project_id) WHERE platform_project_id IS NOT NULL;
