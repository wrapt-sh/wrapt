-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- folder_contract_drop_folder_name_lower: contract step of ADR-0112 (PJ8a). The per-project unique index of the expand step now
-- covers what folder_name_lower covered across the whole workspace, so the global one goes. Dropped concurrently so writes are
-- not blocked.
DROP INDEX CONCURRENTLY IF EXISTS boards.folder_name_lower;
