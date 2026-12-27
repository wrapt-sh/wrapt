-- CRM pricing CP3c release 2 (ADR-0111, ADR-0003 contract step): the legacy per-unit rate and the
-- stored `per_unit` value mode are gone. Qualify every object with the crate's schema
-- (crm.<name>); see ADR-0003.
--
-- Contract, N-1 safe: the previous release (CP3c release 1) neither reads nor writes
-- `unit_price_cents` (its statements select explicit column lists) and treats `per_unit` exactly
-- as `stripe`, so it runs unchanged against the schema after this migration. The one data change
-- turns a `per_unit` pipeline into `stripe` (the seeded `sales`); it changes no other
-- column, no deal and no price snapshot, and does not bump `version`: nothing the API shows
-- changes. `unit_field_key` stays: it is the counted field of a `stripe` pipeline. The pipeline
-- table is tiny; every statement is bounded by the timeouts below.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

UPDATE crm.pipeline SET value_mode = 'stripe' WHERE value_mode = 'per_unit';

-- The mode takes two values now (add NOT VALID, then VALIDATE, as CP1 did).
-- squawk-ignore ban-drop-constraint
ALTER TABLE crm.pipeline DROP CONSTRAINT pipeline_value_mode_check;
ALTER TABLE crm.pipeline
    ADD CONSTRAINT pipeline_value_mode_check CHECK (value_mode IN ('manual', 'stripe')) NOT VALID;
-- squawk-ignore constraint-missing-not-valid
ALTER TABLE crm.pipeline VALIDATE CONSTRAINT pipeline_value_mode_check;

-- The per-unit CHECK names the column, so it goes first; the column's own CHECK goes with it.
-- squawk-ignore ban-drop-constraint
ALTER TABLE crm.pipeline DROP CONSTRAINT pipeline_per_unit_check;
-- squawk-ignore ban-drop-column
ALTER TABLE crm.pipeline DROP COLUMN unit_price_cents;
