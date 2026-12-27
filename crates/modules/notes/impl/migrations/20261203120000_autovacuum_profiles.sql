-- Retention plan D7 (owner R9): autovacuum profiles for the notes tables. `projection` uses P5
-- instead of the plan's P3: its `plain_text` is in a trigram GIN index and is rewritten per edit,
-- so HOT is blocked. `doc_update` also vacuums its TOAST table early (bytea updates).
-- Metadata only: a brief SHARE UPDATE EXCLUSIVE lock per table, nothing rewritten; fillfactor
-- applies to pages written from now on.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE notes.tool_request SET (
    fillfactor = 70,
    autovacuum_vacuum_scale_factor = 0.01,
    autovacuum_vacuum_threshold = 100
);

ALTER TABLE notes.doc_request SET (
    fillfactor = 70,
    autovacuum_vacuum_scale_factor = 0.01,
    autovacuum_vacuum_threshold = 100
);

ALTER TABLE notes.projection_history SET (
    fillfactor = 70,
    autovacuum_vacuum_scale_factor = 0.01,
    autovacuum_vacuum_threshold = 100
);

ALTER TABLE notes.doc_snapshot SET (
    fillfactor = 80,
    autovacuum_vacuum_scale_factor = 0.02
);

ALTER TABLE notes.doc_client SET (
    fillfactor = 80,
    autovacuum_vacuum_scale_factor = 0.02
);

ALTER TABLE notes.projection SET (
    autovacuum_vacuum_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);

ALTER TABLE notes.doc_update SET (
    autovacuum_vacuum_scale_factor = 0.01,
    autovacuum_vacuum_insert_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05,
    toast.autovacuum_vacuum_scale_factor = 0.02
);

ALTER TABLE notes.processed_event SET (
    autovacuum_vacuum_scale_factor = 0.02,
    autovacuum_vacuum_insert_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.1
);
