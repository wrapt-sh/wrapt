-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- flag_key_live: a flag key is unique among live flags only, so a deleted flag releases its key
-- (ADR-0003 "Archive vs delete"; review F4-4). Expand step: the partial unique index is built
-- concurrently; the next migration drops the column constraint it replaces.
-- squawk-ignore prefer-robust-stmts
CREATE UNIQUE INDEX CONCURRENTLY flag_key_live ON experiments.flag (key) WHERE deleted_at IS NULL;
