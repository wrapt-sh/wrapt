-- type_field_contract_drop_type_field_type_key_fkey: contract step of ADR-0112 (PJ8c types seed, release 2 of 3). The composite key type_field_type_project_fk (project_id, type_key) covers it. The previous binary (release 1) never names it.
-- Qualify every object with the crate's schema (tasks.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '120s';

-- squawk-ignore ban-drop-constraint
ALTER TABLE tasks.type_field DROP CONSTRAINT IF EXISTS type_field_type_key_fkey;
