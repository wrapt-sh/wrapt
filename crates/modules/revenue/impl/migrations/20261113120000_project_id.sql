-- project_id: the home project of a revenue source (ADR-0112, PJ7 plan decisions 2 and 6). Expand step only:
-- the column is nullable with no default, so the previous binary (N-1) still inserts sources without it; a null
-- is read as the first project until the contract step. Every revenue.* child row inherits through source_id.
-- The foreign key and indexes follow in their own migrations; the backfill is a batched job
-- (revenue.project_backfill), not SQL (ADR-0003).
-- Qualify every object with the crate's schema (revenue.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE revenue.source ADD COLUMN project_id uuid NULL;
