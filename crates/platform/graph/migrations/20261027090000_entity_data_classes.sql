-- entity_data_classes: the full set of data classes of a graph entity (multi-class entities, ADR-0009, ADR-0008).
-- Expand step only: the column is additive and has no CHECK constraint, because the previous binary (N-1) still
-- inserts rows without it (default '{}') and changes data_class without touching it; readers take the union of
-- data_class and data_classes (ADR-0003 expand/contract).
-- Qualify every object with the crate's schema (graph.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE graph.entity ADD COLUMN data_classes text[] NOT NULL DEFAULT '{}';

-- A small table in development; a large backfill belongs in a job (ADR-0003).
UPDATE graph.entity SET data_classes = ARRAY[data_class] WHERE data_class IS NOT NULL;
