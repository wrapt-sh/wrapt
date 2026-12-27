-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- consent_idempotency_key_index: one consent row per caller key, built without blocking writes (CC1b D10).
-- No IF NOT EXISTS on a concurrent index: it would hide an invalid index from a failed build.
-- squawk-ignore prefer-robust-stmts
CREATE UNIQUE INDEX CONCURRENTLY consent_idempotency_key ON privacy.consent (idempotency_key) WHERE idempotency_key IS NOT NULL;
