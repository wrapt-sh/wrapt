-- type_field_contract_drop_type_field_pkey: contract step of ADR-0112 (PJ8c types seed, release 2 of 3). The per-project unique index type_field_project_key (project_id, type_key, field_key) is the key now. Seeds must set project_id (nullable until release 3). Release 1 never names the primary key.
-- Qualify every object with the crate's schema (tasks.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '120s';

-- squawk-ignore ban-drop-constraint
ALTER TABLE tasks.type_field DROP CONSTRAINT IF EXISTS type_field_pkey;
