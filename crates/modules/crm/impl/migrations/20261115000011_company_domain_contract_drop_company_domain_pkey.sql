-- company_domain_contract_drop_company_domain_pkey: contract step of ADR-0112 (PJ8a). The per-project unique index of the expand step now
-- covers what company_domain_pkey covered across the whole workspace, so the global constraint goes. No foreign key references it.
-- Qualify every object with the crate's schema (crm.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '120s';

-- squawk-ignore ban-drop-constraint
ALTER TABLE crm.company_domain DROP CONSTRAINT IF EXISTS company_domain_pkey;
