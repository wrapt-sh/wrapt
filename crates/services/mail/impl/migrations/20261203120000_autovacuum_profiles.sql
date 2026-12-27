-- Retention plan D7 (owner R9): autovacuum profile P5 for the mail queue. The plan lists it under
-- P3, but every status change sets `updated_at` and `finished_at`, which the partial indexes
-- `message_unfinished_idx` and `message_finished_at_idx` cover, so HOT is blocked and a lower
-- fillfactor would only waste space; the plan's own rule gives P5. Metadata only: a brief SHARE
-- UPDATE EXCLUSIVE lock, nothing rewritten.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE mail.message SET (
    autovacuum_vacuum_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);
