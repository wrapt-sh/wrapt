-- no-transaction
-- run_project_idx: the runs of a project (ADR-0112, PJ5), newest first. Partial like
-- loop_project_idx; built concurrently.
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY run_project_idx
    ON loops.run (project_id, queued_at DESC) WHERE project_id IS NOT NULL;
