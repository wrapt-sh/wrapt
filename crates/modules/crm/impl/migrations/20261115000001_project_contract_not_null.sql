-- project_contract_not_null: contract step of ADR-0112 (PJ8a). The project backfill job has normally set
-- project_id on every row; this file finishes any tail it left (rows written before projects, or a job that
-- did not run to the end) by giving those rows the first project, then makes the column NOT NULL.
-- The tables are small business tables, so the scan under the lock is short. The file is one transaction:
-- when a lock cannot be had in 5 s, a row is locked by another session, the 120 s statement limit is hit or a
-- NULL is written between the UPDATE and SET NOT NULL, it refuses and rolls back whole rather than half-apply.
-- squawk-ignore-file adding-not-nullable-field
-- Qualify every object with the crate's schema (crm.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '120s';

UPDATE crm.pipeline SET project_id = '01930000-0000-7000-8000-00000000de01' WHERE project_id IS NULL;
ALTER TABLE crm.pipeline ALTER COLUMN project_id SET NOT NULL;

UPDATE crm.company SET project_id = '01930000-0000-7000-8000-00000000de01' WHERE project_id IS NULL;
ALTER TABLE crm.company ALTER COLUMN project_id SET NOT NULL;

UPDATE crm.company_domain SET project_id = '01930000-0000-7000-8000-00000000de01' WHERE project_id IS NULL;
ALTER TABLE crm.company_domain ALTER COLUMN project_id SET NOT NULL;

UPDATE crm.person SET project_id = '01930000-0000-7000-8000-00000000de01' WHERE project_id IS NULL;
ALTER TABLE crm.person ALTER COLUMN project_id SET NOT NULL;

UPDATE crm.person_email SET project_id = '01930000-0000-7000-8000-00000000de01' WHERE project_id IS NULL;
ALTER TABLE crm.person_email ALTER COLUMN project_id SET NOT NULL;

UPDATE crm.custom_field_def SET project_id = '01930000-0000-7000-8000-00000000de01' WHERE project_id IS NULL;
ALTER TABLE crm.custom_field_def ALTER COLUMN project_id SET NOT NULL;

UPDATE crm.web_day_asof SET project_id = '01930000-0000-7000-8000-00000000de01' WHERE project_id IS NULL;
ALTER TABLE crm.web_day_asof ALTER COLUMN project_id SET NOT NULL;

UPDATE crm.signal_rule SET project_id = '01930000-0000-7000-8000-00000000de01' WHERE project_id IS NULL;
ALTER TABLE crm.signal_rule ALTER COLUMN project_id SET NOT NULL;
