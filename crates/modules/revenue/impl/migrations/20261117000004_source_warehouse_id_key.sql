-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- source_warehouse_id_key: expand step of ADR-0112 "PJ8h notes". The unique index on the warehouse identity, built
-- concurrently so writes are not blocked; no IF NOT EXISTS, which would hide an invalid index left by a failed build.
-- squawk-ignore prefer-robust-stmts
CREATE UNIQUE INDEX CONCURRENTLY source_warehouse_id_key ON revenue.source (warehouse_id);
