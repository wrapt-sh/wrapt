-- no-transaction
-- loop_project_idx: the loops of a project (ADR-0112, PJ5). Partial: rows with no project (before
-- the backfill) are not indexed. Built concurrently, so writes to loops.loop are not blocked.
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY loop_project_idx
    ON loops.loop (project_id) WHERE project_id IS NOT NULL;
