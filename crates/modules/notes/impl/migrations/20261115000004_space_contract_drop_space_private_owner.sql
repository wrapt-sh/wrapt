-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- space_contract_drop_space_private_owner: contract step of ADR-0112 (PJ8a). The per-project unique index of the expand step now
-- covers what space_private_owner covered across the whole workspace, so the global one goes. Dropped concurrently so writes are
-- not blocked.
DROP INDEX CONCURRENTLY IF EXISTS notes.space_private_owner;
