-- activity_data_classes: the full set of data classes an activity entry was written under (multi-class entities, ADR-0009).
-- Expand step only: the column is additive and has no CHECK constraint, because the previous binary (N-1) still
-- inserts rows without it (default '{}') and readers take the union of data_class and data_classes (ADR-0003).
-- Qualify every object with the crate's schema (events.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE events.activity ADD COLUMN data_classes text[] NOT NULL DEFAULT '{}';

-- A small table in development; a large backfill belongs in a job (ADR-0003).
UPDATE events.activity SET data_classes = ARRAY[data_class] WHERE data_class IS NOT NULL;
