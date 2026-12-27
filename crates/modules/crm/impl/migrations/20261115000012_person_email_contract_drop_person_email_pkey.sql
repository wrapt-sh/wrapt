-- person_email_contract_drop_person_email_pkey: contract step of ADR-0112 (PJ8a). The per-project unique index of the expand step now
-- covers what person_email_pkey covered across the whole workspace, so the global constraint goes. No foreign key references it.
-- Qualify every object with the crate's schema (crm.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '120s';

-- squawk-ignore ban-drop-constraint
ALTER TABLE crm.person_email DROP CONSTRAINT IF EXISTS person_email_pkey;
