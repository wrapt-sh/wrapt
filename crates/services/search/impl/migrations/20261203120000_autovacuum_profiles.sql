-- Retention plan D7 (owner R9): autovacuum profile P5 for the search index tables. Every edit
-- rewrites a document (tsvector, wide text) and every sweep bumps `checked_at`, which is indexed
-- (entity_state_kind_checked_idx), so HOT is blocked and the default fillfactor stays. Metadata
-- only: a brief SHARE UPDATE EXCLUSIVE lock, nothing rewritten.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE search.document SET (
    autovacuum_vacuum_scale_factor = 0.02,
    autovacuum_analyze_scale_factor = 0.05
);

ALTER TABLE search.entity_state SET (
    autovacuum_vacuum_scale_factor = 0.05,
    autovacuum_analyze_scale_factor = 0.05
);
