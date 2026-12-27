-- type_field_contract_primary_key: contract step of ADR-0112 (PJ8c types fk, release 3 of 3). The per-project unique index type_field_project_key (project_id, type_key, field_key) becomes the primary key; project_id is NOT NULL since the file before the one before this. USING INDEX reuses the index and keeps its name.
-- Release 2 never names the key: its inserts use ON CONFLICT (project_id, type_key, field_key), which a primary key satisfies.
-- squawk-ignore-file prefer-robust-stmts
-- Qualify every object with the crate's schema (tasks.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '120s';

ALTER TABLE tasks.type_field ADD CONSTRAINT type_field_project_key PRIMARY KEY USING INDEX type_field_project_key;
