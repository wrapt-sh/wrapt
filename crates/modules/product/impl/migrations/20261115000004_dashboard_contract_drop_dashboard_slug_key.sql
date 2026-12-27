-- dashboard_contract_drop_dashboard_slug_key: contract step of ADR-0112 (PJ8a). The per-project unique index of the expand step now
-- covers what dashboard_slug_key covered across the whole workspace, so the global constraint goes. No foreign key references it.
-- Qualify every object with the crate's schema (product.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '120s';

-- squawk-ignore ban-drop-constraint
ALTER TABLE product.dashboard DROP CONSTRAINT IF EXISTS dashboard_slug_key;
