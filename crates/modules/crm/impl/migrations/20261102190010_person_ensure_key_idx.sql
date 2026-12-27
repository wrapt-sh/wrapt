-- no-transaction
-- person_ensure_key_idx: unique request key for `ensure_person` retries (see person_ensure_key).
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- squawk-ignore prefer-robust-stmts
CREATE UNIQUE INDEX CONCURRENTLY person_ensure_key_idx ON crm.person (ensure_key) WHERE ensure_key IS NOT NULL;
