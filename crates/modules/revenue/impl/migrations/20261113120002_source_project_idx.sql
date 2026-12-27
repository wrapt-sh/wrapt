-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- source_project_idx: expand step of ADR-0112 (PJ7). Built concurrently so writes are not blocked; no IF NOT EXISTS,
-- which would hide an invalid index left by a failed build.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY source_project_idx ON revenue.source (project_id) WHERE project_id IS NOT NULL;
