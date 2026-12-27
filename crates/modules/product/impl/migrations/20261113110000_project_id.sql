-- project_id: the home project of a dashboard and of a saved insight (ADR-0112, PJ7 plan decision 2).
-- Expand step only: the columns are nullable with no default, so the previous binary (N-1) still inserts
-- rows without them; a null is read as the first project until the contract step. Dashboard cards inherit
-- through the dashboard. The foreign keys and indexes follow in their own migrations; the backfill is a
-- batched job (product.project_backfill), not SQL (ADR-0003).
-- Qualify every object with the crate's schema (product.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE product.dashboard ADD COLUMN project_id uuid NULL;
ALTER TABLE product.saved_insight ADD COLUMN project_id uuid NULL;
