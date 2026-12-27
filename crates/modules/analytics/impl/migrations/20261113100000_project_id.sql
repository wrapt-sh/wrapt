-- project_id: the home project of a property and of an annotation (ADR-0112, PJ7 plan decisions 2, 4, 12).
-- Expand step only: the columns are nullable with no default, so the previous binary (N-1) still inserts
-- rows without them; a null is read as the first project until the contract step. Everything keyed by
-- property_id or namespace (keys, hosts, policies, goals, identities, the tracking plan, metrics)
-- inherits through the property. The foreign keys and indexes follow in their own migrations; the
-- backfill is a batched job (analytics.project_backfill), not SQL (ADR-0003).
-- Qualify every object with the crate's schema (analytics.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE analytics.property ADD COLUMN project_id uuid NULL;
ALTER TABLE analytics.annotation ADD COLUMN project_id uuid NULL;
