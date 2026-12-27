-- Retention plan D7 (owner R9): autovacuum profiles for the revenue tables. `archive_outbox`
-- (indexed `flush_id`) and `fetch_request` (`served_gen` and `first_failed_at` are in an index) use
-- P5 instead of the plan's P2 and P3.
-- Metadata only: a brief SHARE UPDATE EXCLUSIVE lock per table, nothing rewritten; fillfactor
-- applies to pages written from now on.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE revenue.build_state SET (
    fillfactor = 50,
    autovacuum_vacuum_scale_factor = 0,
    autovacuum_vacuum_threshold = 50,
    autovacuum_analyze_scale_factor = 0.5
);

ALTER TABLE revenue.archive_flush SET (
    fillfactor = 70,
    autovacuum_vacuum_scale_factor = 0.01,
    autovacuum_vacuum_threshold = 100
);

ALTER TABLE revenue.raw_batch SET (
    fillfactor = 70,
    autovacuum_vacuum_scale_factor = 0.01,
    autovacuum_vacuum_threshold = 100
);

ALTER TABLE revenue.dict_push_claim SET (
    fillfactor = 70,
    autovacuum_vacuum_scale_factor = 0.01,
    autovacuum_vacuum_threshold = 100
);

ALTER TABLE revenue.movement_ledger SET (
    fillfactor = 80,
    autovacuum_vacuum_scale_factor = 0.02
);

ALTER TABLE revenue.customer_state SET (
    fillfactor = 80,
    autovacuum_vacuum_scale_factor = 0.02
);

ALTER TABLE revenue.stripe_event SET (
    fillfactor = 80,
    autovacuum_vacuum_scale_factor = 0.02
);

ALTER TABLE revenue.processed_event SET (
    autovacuum_vacuum_scale_factor = 0.02,
    autovacuum_vacuum_insert_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.1
);

ALTER TABLE revenue.archive_outbox SET (
    autovacuum_vacuum_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);

ALTER TABLE revenue.fetch_request SET (
    autovacuum_vacuum_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);

