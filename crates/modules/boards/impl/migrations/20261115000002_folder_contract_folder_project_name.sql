-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- folder_contract_folder_project_name: contract step of ADR-0112 (PJ8a). Folder names were unique across the whole
-- workspace (folder_name_lower); they become unique per project. Built concurrently so writes are not blocked; no
-- IF NOT EXISTS, which would hide an invalid index left by a failed build. The next file drops the global index.
-- squawk-ignore prefer-robust-stmts
CREATE UNIQUE INDEX CONCURRENTLY folder_project_name ON boards.folder (project_id, lower(name));
