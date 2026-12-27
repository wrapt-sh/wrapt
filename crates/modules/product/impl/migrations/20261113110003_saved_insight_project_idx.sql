-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- saved_insight_project_idx: expand step of ADR-0112 (PJ7). Built concurrently so writes are not blocked; no IF NOT EXISTS,
-- which would hide an invalid index left by a failed build. The unique index sits beside the old global
-- one (nulls are distinct, so it builds while project_id is nullable); the contract step drops the old.
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY saved_insight_project_idx ON product.saved_insight (project_id) WHERE project_id IS NOT NULL;
