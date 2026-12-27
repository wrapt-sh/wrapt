-- no-transaction
-- folder_project_idx: the folders of a project (ADR-0112, PJ5). Partial like board_project_idx;
-- built concurrently.
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY folder_project_idx
    ON boards.folder (project_id) WHERE project_id IS NOT NULL;
