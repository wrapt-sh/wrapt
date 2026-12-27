-- project_id: the home project of an experiment, a flag and a layer (ADR-0112, PJ7 plan decision 2).
-- Expand step only: the columns are nullable with no default, so the previous binary (N-1) still inserts
-- rows without them; a null is read as the first project until the contract step. Everything keyed by
-- experiment_id, flag_id or layer_id inherits through its parent. The foreign keys and indexes follow in
-- their own migrations; the backfill is a batched job (ab.project_backfill), not SQL (ADR-0003).
-- Qualify every object with the crate's schema (experiments.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE experiments.experiment ADD COLUMN project_id uuid NULL;
ALTER TABLE experiments.flag ADD COLUMN project_id uuid NULL;
ALTER TABLE experiments.layer ADD COLUMN project_id uuid NULL;
