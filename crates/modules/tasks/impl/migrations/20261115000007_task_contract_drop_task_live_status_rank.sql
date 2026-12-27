-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- task_contract_drop_task_live_status_rank: contract step of ADR-0112 (PJ8a). The per-project unique index of the expand step now
-- covers what task_live_status_rank covered across the whole workspace, so the global one goes. Dropped concurrently so writes are
-- not blocked.
DROP INDEX CONCURRENTLY IF EXISTS tasks.task_live_status_rank;
