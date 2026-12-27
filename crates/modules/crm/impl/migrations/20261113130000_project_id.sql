-- project_id: the home project of the crm rows (ADR-0112, PJ6).
-- Expand step only: every column is nullable with no default, so the previous binary (N-1) still inserts
-- rows without it; a null is read as the Default project until the contract step (PJ8). The foreign keys
-- are NOT VALID in a later file, the indexes are built concurrently in their own files, and the
-- backfill is a batched job, not SQL (ADR-0003).
-- Qualify every object with the crate's schema (crm.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE crm.pipeline ADD COLUMN project_id uuid NULL;
ALTER TABLE crm.company ADD COLUMN project_id uuid NULL;
ALTER TABLE crm.company_domain ADD COLUMN project_id uuid NULL;
ALTER TABLE crm.person ADD COLUMN project_id uuid NULL;
ALTER TABLE crm.person_email ADD COLUMN project_id uuid NULL;
ALTER TABLE crm.custom_field_def ADD COLUMN project_id uuid NULL;
ALTER TABLE crm.web_day_asof ADD COLUMN project_id uuid NULL;
ALTER TABLE crm.signal_rule ADD COLUMN project_id uuid NULL;
