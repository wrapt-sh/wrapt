-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- label_contract_drop_label_name: contract step of ADR-0112 (PJ8a). The per-project unique index of the expand step now
-- covers what label_name covered across the whole workspace, so the global one goes. Dropped concurrently so writes are
-- not blocked.
DROP INDEX CONCURRENTLY IF EXISTS tasks.label_name;
