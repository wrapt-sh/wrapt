-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- flag_contract_drop_flag_key_live: contract step of ADR-0112 (PJ8b). The per-project unique index of the expand step now
-- covers what flag_key_live covered across the whole workspace, so the global one goes. Dropped concurrently so writes are
-- not blocked.
DROP INDEX CONCURRENTLY IF EXISTS experiments.flag_key_live;
