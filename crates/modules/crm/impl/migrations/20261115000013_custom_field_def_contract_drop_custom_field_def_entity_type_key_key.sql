-- custom_field_def_contract_drop_custom_field_def_entity_type_key_key: contract step of ADR-0112 (PJ8a). The per-project unique index of the expand step now
-- covers what custom_field_def_entity_type_key_key covered across the whole workspace, so the global constraint goes. No foreign key references it.
-- Qualify every object with the crate's schema (crm.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '120s';

-- squawk-ignore ban-drop-constraint
ALTER TABLE crm.custom_field_def DROP CONSTRAINT IF EXISTS custom_field_def_entity_type_key_key;
