-- no-transaction
-- board_project_idx: the boards of a project (ADR-0112, PJ5). Partial: rows with no project
-- (before the backfill) are not indexed. Built concurrently, so writes to boards.board are not
-- blocked.
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY board_project_idx
    ON boards.board (project_id) WHERE project_id IS NOT NULL;
