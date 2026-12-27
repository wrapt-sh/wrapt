-- Retention plan D7 (owner R9): autovacuum profile P5 for the idempotency ledger. The plan lists
-- it under P2, but both of its updates set `expires_at`, which is indexed
-- (idempotency_expires_at_idx), so HOT is blocked and a low fillfactor would only waste space; the
-- plan's own rule gives P5. Metadata only: a brief SHARE UPDATE EXCLUSIVE lock, nothing rewritten.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE api.idempotency SET (
    autovacuum_vacuum_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);
