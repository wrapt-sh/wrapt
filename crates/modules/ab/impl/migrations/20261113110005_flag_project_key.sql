-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- flag_project_key: expand step of ADR-0112 (PJ7). Built concurrently so writes are not blocked; no IF NOT EXISTS,
-- which would hide an invalid index left by a failed build. The unique index sits beside the old global
-- one (nulls are distinct, so it builds while project_id is nullable); the contract step drops the old.
-- squawk-ignore prefer-robust-stmts
CREATE UNIQUE INDEX CONCURRENTLY flag_project_key ON experiments.flag (project_id, key) WHERE deleted_at IS NULL;
